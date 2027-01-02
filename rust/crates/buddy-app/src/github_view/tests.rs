use super::*;
use buddy_core::github::{PullRef, RepositoryRef};
use std::sync::{Arc, Mutex};

#[gpui_kit::test]
fn sidebar_open_effect_is_not_retained_in_tabs_or_history(cx: &mut gpui_kit::TestAppContext) {
    use crate::shell::navigation::{Destination, Tabs};
    use std::{cell::Cell, rc::Rc};
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                let entity = cx.new(|cx| GitHubView::new(window, cx));
                entity.update(cx, |view, cx| {
                    view.change_account(Some(account("First")), cx)
                });
                let recorded = Rc::new(Cell::new(0));
                for mut link in entity.read(cx).sidebar(entity.clone(), cx) {
                    let counter = recorded.clone();
                    link.on_open = Rc::new(move |_| counter.set(counter.get() + 1));
                    let mut tabs = Tabs::default();
                    for _ in 0..2 {
                        // Use the actual shell click entry point, then retain its
                        // destination without any observer replacing that object.
                        tabs.open(link.open(cx).unwrap());
                        (tabs.current().unwrap().restore)(window, cx);
                    }
                    let expected = recorded.get();
                    let key = tabs.active.clone().unwrap();
                    tabs.open(Destination::section(None));
                    tabs.travel(false);
                    (tabs.current().unwrap().restore)(window, cx);
                    tabs.travel(true);
                    tabs.cycle(true);
                    (tabs.current().unwrap().restore)(window, cx);
                    tabs.open(Destination::section(None));
                    tabs.close("dashboard");
                    assert_eq!(tabs.active.as_deref(), Some(key.as_str()));
                    (tabs.current().unwrap().restore)(window, cx);
                    assert_eq!(
                        recorded.get(),
                        expected,
                        "tab/history/close restores must not record opens"
                    );
                }
                assert_eq!(
                    recorded.get(),
                    8,
                    "only the two explicit clicks per mode count"
                );
                entity
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn explicit_pr_opens_count_repeated_requests_but_restored_tabs_do_not(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                let entity = cx.new(|cx| GitHubView::new(window, cx));
                let mut recorded = Vec::new();
                entity.update(cx, |view, cx| {
                    view.change_account(Some(account("First")), cx);
                    for mode in PrMode::ALL.into_iter().chain([PrMode::NeedANudge]) {
                        view.open_pr_list_with(mode, cx, |mode, _| recorded.push(mode));
                        assert_eq!(view.route, Route::Pulls(mode));
                    }
                });
                assert_eq!(
                    recorded.len(),
                    5,
                    "a repeated open is still an explicit request"
                );
                let destination = entity.read(cx).destination(entity.clone(), cx);
                entity.update(cx, |view, cx| view.navigate(Route::Repositories, cx));
                // No Runtime global exists in this fixture. A tracked restore would
                // try to dispatch a write and panic; a read-only restore must work.
                (destination.restore)(window, cx);
                assert_eq!(entity.read(cx).route, Route::Pulls(PrMode::NeedANudge));
                entity
            })
        }))
        .unwrap();
}

#[derive(Default)]
struct WriteFixture(Mutex<Vec<github::ApiRequest>>);
impl github::Transport for WriteFixture {
    fn request<'a>(
        &'a self,
        _: &'a AccountScope,
        request: github::ApiRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let write = request.is_write;
            self.0.lock().unwrap().push(request);
            Ok(github::ApiResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: if write {
                    serde_json::json!({"id":7})
                } else {
                    serde_json::json!({"data":{"repository":{"pullRequest":{
                        "comments":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}},
                        "reviews":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}
                    }}}})
                },
            })
        })
    }
}

fn write_fixture_view(
    cx: &mut gpui_kit::TestAppContext,
    transport: Arc<WriteFixture>,
) -> Entity<GitHubView> {
    let (_, entity) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.clients = GitHubClients::with_transport(transport);
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Pull(pull(), PullTab::Conversation), cx);
                    view
                })
            })
        }))
        .unwrap();
    entity
}

pub(super) fn wait_for_write(cx: &mut gpui_kit::TestAppContext, view: &Entity<GitHubView>) {
    cx.run_until_parked();
    assert!(
        cx.update(|cx| !view.read(cx).write_busy),
        "The fixture write did not finish"
    );
}

#[gpui_kit::test]
fn confirmed_comment_does_not_erase_a_newer_unsubmitted_draft(cx: &mut gpui_kit::TestAppContext) {
    let transport = Arc::new(WriteFixture::default());
    let view = write_fixture_view(cx, transport.clone());
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.prepare(
                WriteAction::Comment {
                    pull: pull(),
                    body: "Reviewed body".into(),
                },
                cx,
            )
        })
    });
    // The editor remains editable while the immutable confirmation is open.
    // Use its real window so GPUI performs the normal deferred draft clearing.
    cx.update(|cx| {
        let window = cx.windows()[0];
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    drop(view.render(window, cx));
                    view.draft.update(cx, |input, cx| {
                        input.set_value("New unsent draft", window, cx)
                    });
                    view.confirm(cx);
                })
            })
            .unwrap();
    });
    wait_for_write(cx, &view);
    cx.update(|cx| {
        let window = cx.windows()[0];
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    drop(view.render(window, cx));
                    assert_eq!(view.draft.read(cx).value().to_string(), "New unsent draft");
                })
            })
            .unwrap();
    });
    let calls = transport.0.lock().unwrap();
    let sent: Vec<_> = calls.iter().filter(|call| call.is_write).collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body.as_ref().unwrap()["body"], "Reviewed body");
}

#[gpui_kit::test]
fn two_bot_requests_keep_independent_watches_for_the_same_pr(cx: &mut gpui_kit::TestAppContext) {
    let view = write_fixture_view(cx, Arc::new(WriteFixture::default()));
    for action in [
        WriteAction::RequestCodeRabbit { pull: pull() },
        WriteAction::RequestCopilot { pull: pull() },
    ] {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                if view.must_reload {
                    let context = LoadContext {
                        ticket: view.selection.begin().unwrap(),
                        force: true,
                        more: false,
                        write_key: view.current_write_key(),
                        can_unlock: true,
                    };
                    view.receive_load(context, Ok(PageData::default()));
                }
                view.prepare(action, cx);
                assert!(view.pending.is_some());
                view.confirm(cx);
            })
        });
        wait_for_write(cx, &view);
    }
    cx.update(|cx| {
        view.update(cx, |view, _| {
            assert_eq!(view.review_watches.len(), 2);
            assert!(
                view.review_watches
                    .values()
                    .any(|watch| watch.kind == github::ReviewKind::CodeRabbit)
            );
            assert!(
                view.review_watches
                    .values()
                    .any(|watch| watch.kind == github::ReviewKind::Copilot)
            );
            let rabbit = view
                .review_watches
                .keys()
                .find(|(_, kind)| *kind == github::ReviewKind::CodeRabbit)
                .unwrap()
                .clone();
            view.record_review_result(
                rabbit.clone(),
                Ok(github::ReviewProgress::Completed { url: None }),
            );
            assert_eq!(view.review_watches.len(), 1);
            assert_eq!(
                view.review_watches.values().next().unwrap().kind,
                github::ReviewKind::Copilot
            );
            assert!(view.review_status[&rabbit].contains("review is available"));
            let copilot = view.review_watches.keys().next().unwrap().clone();
            assert!(view.review_status[&copilot].contains("review requested"));
            view.record_review_result(
                copilot.clone(),
                Ok(github::ReviewProgress::Completed { url: None }),
            );
            assert!(view.review_watches.is_empty());
            assert!(view.review_status[&copilot].contains("review is available"));
        })
    });
}

fn sound_fixture(cx: &mut gpui_kit::TestAppContext) -> Entity<GitHubView> {
    let view = write_fixture_view(cx, Arc::new(WriteFixture::default()));
    for action in [
        WriteAction::RequestCodeRabbit { pull: pull() },
        WriteAction::RequestCopilot { pull: pull() },
    ] {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                if view.must_reload {
                    let context = LoadContext {
                        ticket: view.selection.begin().unwrap(),
                        force: true,
                        more: false,
                        write_key: view.current_write_key(),
                        can_unlock: true,
                    };
                    view.receive_load(context, Ok(PageData::default()));
                }
                view.prepare(action, cx);
                view.confirm(cx);
            })
        });
        wait_for_write(cx, &view);
    }
    view
}

fn sound_settings(cx: &mut App, enabled: bool, path: &str) {
    let mut config = Settings::global(cx).config.clone();
    config.notifications.play_sound_on_review_complete = enabled;
    config.notifications.review_complete_sound_path = path.into();
    Settings::replace(cx, config);
}

#[gpui_kit::test]
fn review_sound_consumes_each_completion_once_without_opening_audio(
    cx: &mut gpui_kit::TestAppContext,
) {
    let entity = sound_fixture(cx);
    cx.update(|cx| {
        // Change settings after the review was requested, as a user can.
        sound_settings(cx, true, "fixture-current.wav");
        entity.update(cx, |view, cx| {
            let ticket = view.selection.ticket().unwrap();
            let keys: Vec<_> = view.review_watches.keys().cloned().collect();
            assert_eq!(keys.len(), 2);
            let mut recording_sink = Vec::new();
            for key in keys {
                assert!(
                    view.complete_review_poll(
                        &ticket,
                        vec![(key.clone(), Ok(github::ReviewProgress::Waiting))],
                        cx
                    )
                    .is_empty()
                );
                assert!(
                    view.complete_review_poll(
                        &ticket,
                        vec![(key.clone(), Err(GitHubError::Network))],
                        cx
                    )
                    .is_empty()
                );
                let completed = || Ok(github::ReviewProgress::Completed { url: None });
                recording_sink.extend(view.complete_review_poll(
                    &ticket,
                    vec![(key.clone(), completed())],
                    cx,
                ));
                // A failed device attempt cannot replay the consumed watch.
                assert!(
                    view.complete_review_poll(&ticket, vec![(key.clone(), completed())], cx)
                        .is_empty()
                );
                assert!(view.review_status[&key].contains("review is available"));
            }
            assert_eq!(
                recording_sink,
                ["fixture-current.wav", "fixture-current.wav"]
            );
            assert!(view.review_watches.is_empty());
            let untracked = ("untracked".into(), github::ReviewKind::Copilot);
            assert!(
                view.complete_review_poll(
                    &ticket,
                    vec![(
                        untracked,
                        Ok(github::ReviewProgress::Completed { url: None })
                    )],
                    cx
                )
                .is_empty()
            );
        });
    });
}

#[gpui_kit::test]
fn review_sound_honors_disabled_and_empty_current_settings(cx: &mut gpui_kit::TestAppContext) {
    let entity = sound_fixture(cx);
    cx.update(|cx| {
        sound_settings(cx, false, "fixture.wav");
        entity.update(cx, |view, cx| {
            let ticket = view.selection.ticket().unwrap();
            let keys: Vec<_> = view.review_watches.keys().cloned().collect();
            for (index, key) in keys.into_iter().enumerate() {
                if index == 1 {
                    sound_settings(cx, true, "");
                }
                assert!(
                    view.complete_review_poll(
                        &ticket,
                        vec![(key, Ok(github::ReviewProgress::Completed { url: None }))],
                        cx
                    )
                    .is_empty()
                );
            }
            assert!(view.review_watches.is_empty());
        });
    });
}

#[gpui_kit::test]
fn review_sound_rejects_stale_account_and_returned_selection_results(
    cx: &mut gpui_kit::TestAppContext,
) {
    let entity = sound_fixture(cx);
    cx.update(|cx| {
        sound_settings(cx, true, "fixture.wav");
        entity.update(cx, |view, cx| {
            let old = view.selection.ticket().unwrap();
            let key = view.review_watches.keys().next().unwrap().clone();
            let result = || {
                vec![(
                    key.clone(),
                    Ok(github::ReviewProgress::Completed { url: None }),
                )]
            };
            view.change_account(Some(account("Second")), cx);
            assert!(view.complete_review_poll(&old, result(), cx).is_empty());
            view.change_account(Some(account("First")), cx);
            view.navigate(Route::Pull(pull(), PullTab::Conversation), cx);
            assert!(view.complete_review_poll(&old, result(), cx).is_empty());
            assert!(view.review_watches.contains_key(&key));
            let fresh = view.selection.ticket().unwrap();
            assert_eq!(
                view.complete_review_poll(&fresh, result(), cx),
                ["fixture.wav"]
            );
        });
    });
}

fn pull() -> PullRef {
    PullRef::new(RepositoryRef::parse("team/private").unwrap(), 7).unwrap()
}
pub(super) fn account(user: &str) -> AccountScope {
    AccountScope::new(user, "team").unwrap()
}
pub(super) fn setup(cx: &mut App) {
    gpui_kit::init(cx);
    let mut config = buddy_core::config::AppConfig::default();
    config.github.accounts = ["First", "Second"]
        .into_iter()
        .map(|username| buddy_core::config::GitHubAccount {
            username: username.into(),
            org: "team".into(),
            repo_root: None,
            usage_provider: None,
            extra: BTreeMap::new(),
        })
        .collect();
    crate::theme::install(&config, cx);
    cx.set_global(Settings::new(config));
}

#[gpui_kit::test]
fn changing_the_merged_window_invalidates_the_old_list_and_inflight_result(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Pulls(PrMode::RecentlyMerged), cx);
                    view.data = Some(PageData {
                        title: "Old seven-day list".into(),
                        ..Default::default()
                    });
                    let old = view.selection.begin().unwrap();
                    let mut updated = Settings::global(cx).config.clone();
                    updated.pr.recently_merged_days = 1.0;
                    Settings::replace(cx, updated);
                    view.reconcile(cx);
                    assert!(
                        view.data.is_none(),
                        "the old date window must not remain visible after a Settings edit"
                    );
                    assert!(!view.selection.accepts(&old));
                    view
                })
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn drafts_survive_appearance_updates_and_clear_with_the_account_and_confirmation(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Pull(pull(), PullTab::Conversation), cx);
                    drop(view.render(window, cx));
                    view.draft.update(cx, |input, cx| {
                        input.set_value("Private\nmultiline draft", window, cx)
                    });
                    let mut appearance = Settings::global(cx).config.clone();
                    appearance.ui.font_family = "Fixture font".into();
                    Settings::replace(cx, appearance);
                    view.reconcile(cx);
                    drop(view.render(window, cx));
                    assert_eq!(
                        view.draft.read(cx).value().to_string(),
                        "Private\nmultiline draft"
                    );
                    view.prepare(
                        WriteAction::Comment {
                            pull: pull(),
                            body: "Private draft".into(),
                        },
                        cx,
                    );
                    assert!(view.pending.is_some());
                    view.data = Some(PageData {
                        title: "First account private data".into(),
                        ..Default::default()
                    });
                    view.change_account(Some(account("Second")), cx);
                    assert!(view.pending.is_none());
                    assert!(view.data.is_none());
                    drop(view.render(window, cx));
                    assert!(view.draft.read(cx).value().is_empty());
                    assert!(view.nudge_email.read(cx).value().is_empty());
                    view
                })
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn stale_results_and_failed_reload_cannot_replace_another_account_or_unlock_an_unknown_write(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| {
                let mut view = GitHubView::new(window, cx);
                view.change_account(Some(account("First")), cx);
                view.navigate(Route::Pull(pull(), PullTab::Conversation), cx);
                let stale = view.selection.begin().unwrap();
                let key = view.current_write_key().unwrap();
                view.write_locks.insert(key.clone(), view.route.clone());
                view.update_write_guard();
                assert!(view.must_reload);
                view.change_account(Some(account("Second")), cx);
                view.navigate(Route::Pull(pull(), PullTab::Conversation), cx);
                view.receive_load(
                    LoadContext {
                        ticket: stale,
                        force: true,
                        more: false,
                        write_key: Some(key.clone()),
                        can_unlock: true,
                    },
                    Ok(PageData {
                        title: "Leaked First data".into(),
                        ..Default::default()
                    }),
                );
                assert!(view.data.is_none());
                assert!(view.write_locks.contains_key(&key));
                view.change_account(Some(account("First")), cx);
                view.navigate(Route::Pull(pull(), PullTab::Conversation), cx);
                assert!(view.must_reload);
                view.status = Some("Comment posted; refresh to read it.".into());
                let request = LoadContext {
                    ticket: view.selection.begin().unwrap(),
                    force: true,
                    more: false,
                    write_key: Some(key.clone()),
                    can_unlock: true,
                };
                view.receive_load(request, Err(GitHubError::Timeout));
                assert!(view.must_reload);
                assert_eq!(
                    view.status.as_deref(),
                    Some("Comment posted; refresh to read it.")
                );
                assert!(view.error.is_some());
                let request = LoadContext {
                    ticket: view.selection.begin().unwrap(),
                    force: true,
                    more: false,
                    write_key: Some(key.clone()),
                    can_unlock: false,
                };
                view.receive_load(request, Ok(PageData::default()));
                assert!(
                    view.must_reload,
                    "a read begun during the write cannot unlock it"
                );
                view.navigate(Route::Pull(pull(), PullTab::Files), cx);
                let request = LoadContext {
                    ticket: view.selection.begin().unwrap(),
                    force: true,
                    more: false,
                    write_key: Some(key.clone()),
                    can_unlock: true,
                };
                view.receive_load(request, Ok(PageData::default()));
                assert!(
                    view.must_reload,
                    "refreshing file diffs cannot verify whether the uncertain comment was posted"
                );
                view.navigate(Route::Pull(pull(), PullTab::Conversation), cx);
                let request = LoadContext {
                    ticket: view.selection.begin().unwrap(),
                    force: true,
                    more: false,
                    write_key: Some(key),
                    can_unlock: true,
                };
                view.receive_load(request, Ok(PageData::default()));
                assert!(!view.must_reload);
                view
            })
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn assistant_context_tracks_current_route_without_fetching_hidden_details(
    cx: &mut gpui_kit::TestAppContext,
) {
    let transport = Arc::new(WriteFixture::default());
    let view = write_fixture_view(cx, transport);
    cx.update(|cx| {
        view.update(cx, |view, _| {
            view.data = Some(PageData {
                title: "Synthetic pull request".into(),
                rows: vec![data::Row {
                    body: Some("Visible PR discussion".into()),
                    ..data::Row::text("Comment", "By fixture-member")
                }],
                ..Default::default()
            });
            let context = view.assistant_context();
            assert!(context.preamble().contains("Visible PR discussion"));
            assert_eq!(context.kind, "pr-detail");
            assert!(context.summary.contains(&pull().repository.full_name()));
            assert!(context.summary.contains(&format!("#{}", pull().number)));
            assert_eq!(context.suggestions()[0], "Summarize this PR");
            view.route = Route::Repository(pull().repository.clone(), RepoTab::Issues);
            let repo = view.assistant_context();
            assert_eq!(repo.kind, "repo-detail");
            assert!(repo.summary.contains("Issues"));
            assert!(!repo.summary.contains("Pull Request #"));
            view.route = Route::Pulls(PrMode::NeedsReview);
            assert_eq!(
                view.assistant_context().suggestions()[1],
                "What needs my review?"
            );
            view.data.as_mut().unwrap().rows[0].body = Some("界".repeat(40_000));
            assert_eq!(view.assistant_context().details.chars().count(), 32_000);
        })
    });
}

#[gpui_kit::test]
fn terminal_context_follows_repository_routes_without_inventing_list_context(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    let repo = RepositoryRef::parse("team/private").unwrap();
                    for route in [
                        Route::Pull(pull(), PullTab::Files),
                        Route::Repository(repo.clone(), RepoTab::Commits),
                        Route::Issue(repo.clone(), 3),
                        Route::Commit(repo, "abc".into()),
                    ] {
                        view.route = route;
                        let context = view.terminal_context(cx).unwrap();
                        assert_eq!(context.repo_slug.as_deref(), Some("team/private"));
                        assert_eq!(context.title, "private");
                        assert_eq!(context.cwd, "");
                    }
                    view.route = Route::Pulls(PrMode::MyPrs);
                    assert!(view.terminal_context(cx).is_none());
                    view
                })
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn global_tabs_restore_account_and_route_and_badges_never_cross_accounts(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                let view = cx.new(|cx| GitHubView::new(window, cx));
                view.update(cx, |view, cx| {
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Pull(pull(), PullTab::Files), cx);
                    view.mode_badges
                        .insert(PrMode::MyPrs.key().into(), (3, Instant::now()));
                });
                let destination = view.read(cx).destination(view.clone(), cx);
                let links = view.read(cx).sidebar(view.clone(), cx);
                assert_eq!(links[0].destination.badge.as_ref().unwrap().count, 3);
                assert!(links[1].destination.badge.is_none());
                view.update(cx, |view, cx| {
                    view.change_account(Some(account("Second")), cx);
                    view.navigate(Route::Repositories, cx);
                    // Merged PR list badges belong to all configured accounts, so
                    // switching the org-browsing account pill preserves them.
                    assert_eq!(
                        view.mode_badges.get(PrMode::MyPrs.key()).map(|(c, _)| *c),
                        Some(3)
                    );
                });
                (destination.restore)(window, cx);
                assert_eq!(view.read(cx).account, Some(account("First")));
                assert_eq!(view.read(cx).route, Route::Pull(pull(), PullTab::Files));
                // Changing configured accounts clears merged PR badges.
                Settings::update(cx, |config| config.github.accounts.truncate(1));
                view.update(cx, |view, cx| {
                    view.reconcile(cx);
                    assert!(view.mode_badges.is_empty());
                });
                view
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn removing_an_account_invalidates_tabs_history_and_retained_sidebar_callbacks(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                let view = cx.new(|cx| GitHubView::new(window, cx));
                view.update(cx, |view, cx| {
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Pull(pull(), PullTab::Files), cx);
                });
                let stale = view.read(cx).destination(view.clone(), cx);
                let sidebar = view.read(cx).sidebar(view.clone(), cx);
                let mut tabs = crate::shell::navigation::Tabs::default();
                tabs.open(crate::shell::navigation::Destination::section(None));
                tabs.open(stale.clone());
                tabs.open(crate::shell::navigation::Destination::section(Some(
                    crate::app::Section::Settings,
                )));
                tabs.travel(false); // Removed account is active, and also occurs in Back/Forward history.
                let mut config = Settings::global(cx).config.clone();
                config
                    .github
                    .accounts
                    .retain(|account| account.username == "Second");
                Settings::replace(cx, config);
                view.update(cx, |view, cx| {
                    view.reconcile(cx);
                    view.navigate(Route::Repositories, cx);
                });
                assert!(!(stale.available)(cx));
                assert!(tabs.prune_unavailable(cx));
                assert!(tabs.items.iter().all(|tab| tab.key != stale.key));
                let ticket = view.update(cx, |view, _| view.selection.begin().unwrap());
                (stale.restore)(window, cx);
                assert_eq!(view.read(cx).account, Some(account("Second")));
                assert_eq!(view.read(cx).route, Route::Repositories);
                assert!(
                    view.read(cx).selection.accepts(&ticket),
                    "stale callbacks must not start a new selection/read"
                );
                // Sidebar PR links stay available while at least one account remains configured,
                // then become unavailable once every account is removed.
                assert!(sidebar.iter().all(|link| (link.destination.available)(cx)));
                let mut empty_config = Settings::global(cx).config.clone();
                empty_config.github.accounts.clear();
                Settings::replace(cx, empty_config);
                for link in sidebar {
                    assert!(link.open(cx).is_none());
                    (link.destination.restore)(window, cx);
                }
                assert_eq!(view.read(cx).account, None);
                assert_eq!(view.read(cx).route, Route::Pulls(PrMode::MyPrs));
                tabs.travel(false);
                assert_eq!(tabs.active.as_deref(), Some("dashboard"));
                tabs.travel(true);
                assert_ne!(tabs.active.as_deref(), Some(stale.key.as_str()));
                view
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn back_discards_removed_accounts_routes_instead_of_reopening_under_another_account(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.change_account(Some(account("First")), cx);
                    // Simulate navigating from MyPrs -> Second's PR -> First's Repositories.
                    view.history
                        .push((Some(account("First")), Route::Pulls(PrMode::MyPrs)));
                    view.history.push((
                        Some(account("Second")),
                        Route::Pull(pull(), PullTab::Conversation),
                    ));
                    view.route = Route::Repositories;
                    // Remove Second from configured_accounts before clicking Back.
                    view.configured_accounts.retain(|a| a.username() == "First");
                    view.go_back(cx);
                    assert_eq!(
                        view.route,
                        Route::Pulls(PrMode::MyPrs),
                        "Back must skip Second's removed-account PR route and land on MyPrs"
                    );
                    assert_eq!(view.account, Some(account("First")));
                    view
                })
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn same_username_across_two_orgs_withholds_merged_assistant_context(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    let org_a = AccountScope::new("alice", "org-a").unwrap();
                    let org_b = AccountScope::new("alice", "org-b").unwrap();
                    view.route = Route::Pulls(PrMode::MyPrs);
                    let mut row_a = data::Row::text("#1 Org A private", "org-a/repo");
                    row_a.account = Some(org_a);
                    let mut row_b = data::Row::text("#2 Org B private", "org-b/repo");
                    row_b.account = Some(org_b);
                    view.data = Some(PageData {
                        title: "My PRs".into(),
                        rows: vec![row_a, row_b],
                        ..Default::default()
                    });
                    let ctx = view.assistant_context();
                    assert!(
                        ctx.multi_account,
                        "same username across two orgs must still trigger multi-scope withholding"
                    );
                    assert!(ctx.details.is_empty());
                    assert!(ctx.preamble_for("alice").is_err());
                    view
                })
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn single_account_hydrates_legacy_pr_cache_key_and_mixed_failure_preserves_timed_out_cache(
    cx: &mut gpui_kit::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let cache_path = dir.path().join(buddy_core::data_cache::FILE_NAME);
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let first = account("First");
    let second = account("Second");

    let pull_summary = github::PullSummary {
        target: github::PullRef::new(github::RepositoryRef::new("team", "alpha").unwrap(), 15)
            .unwrap(),
        repo_full_name: Some("team/alpha".into()),
        repository_id: Some(77),
        title: "Legacy cached pull".into(),
        author: "First".into(),
        author_avatar_url: None,
        body: None,
        state: "OPEN".into(),
        created_at: "2026-12-01T00:00:00Z".into(),
        updated_at: "2026-12-02T00:00:00Z".into(),
        merged_at: None,
        head_branch: "feat".into(),
        base_branch: "main".into(),
        head_sha: "a".repeat(40),
        draft: false,
        i_approved: false,
        approval_count: Some(0),
        assignee_count: Some(0),
        labels: Vec::new(),
        review_decision: None,
        thread_count: 0,
        threads_resolved: Some(0),
        threads_unresolved: Some(0),
        changed_files: 1,
        assignees: Vec::new(),
        requested_reviewers: Vec::new(),
        latest_reviews: Vec::new(),
        commit_count: None,
        comment_count: None,
        closing_issues: Vec::new(),
    };

    // 1. Legacy single-account key (`pr:<account>:<mode>:d<days>`) hydrates on upgrade.
    let seed = buddy_core::data_cache::DataCache::open(Some(cache_path.clone()), now_ms);
    let generation = seed.clear_generation();
    let legacy_key = format!("pr:{}:my-prs:d7", first.key());
    seed.put(
        generation,
        &legacy_key,
        &buddy_core::data_cache::CachedGitHubRoute::Pulls {
            mode: PrMode::MyPrs,
            items: vec![pull_summary],
            truncated: false,
        },
        now_ms - 10_000,
    )
    .unwrap()
    .commit()
    .unwrap();
    // Seed unrelated org-repos entries for both accounts for the mixed-failure check below.
    let first_repos_key = format!("org-repos:{}", first.key());
    let second_repos_key = format!("org-repos:{}", second.key());
    let empty_repos = buddy_core::data_cache::CachedGitHubRoute::Repositories {
        page: github::Page {
            items: Vec::new(),
            next: None,
            truncated: false,
        },
    };
    seed.put(generation, &first_repos_key, &empty_repos, now_ms - 10_000)
        .unwrap()
        .commit()
        .unwrap();
    seed.put(generation, &second_repos_key, &empty_repos, now_ms - 10_000)
        .unwrap()
        .commit()
        .unwrap();

    let cache = Arc::new(buddy_core::data_cache::DataCache::open(
        Some(cache_path),
        now_ms,
    ));

    // Single-account hydration hits legacy key.
    let mut single_config = buddy_core::config::AppConfig::default();
    single_config
        .github
        .accounts
        .push(buddy_core::config::GitHubAccount {
            username: "First".into(),
            org: "team".into(),
            repo_root: None,
            usage_provider: None,
            extra: Default::default(),
        });
    single_config.pr.recently_merged_days = 7.0;

    struct MixedFailureTransport;
    impl github::Transport for MixedFailureTransport {
        fn request<'a>(
            &'a self,
            account: &'a AccountScope,
            _: github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                if account.username().eq_ignore_ascii_case("First") {
                    Err(GitHubError::Timeout)
                } else {
                    Err(GitHubError::Authentication)
                }
            })
        }
    }

    let clients = GitHubClients::with_transport(Arc::new(MixedFailureTransport));
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&single_config, cx);
            cx.set_global(Settings::new(single_config));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            crate::data_cache::install_for_test(cache.clone(), None, clients, cx);
            let first_scope = first.clone();
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(move |cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.change_account(Some(first_scope), cx);
                    let hydrated = view
                        .data
                        .as_ref()
                        .expect("legacy single-account key should hydrate");
                    assert_eq!(hydrated.rows.len(), 1);
                    assert_eq!(hydrated.rows[0].title, "#15 Legacy cached pull");
                    view
                })
            })
        }))
        .unwrap();

    // 2. Add Second, trigger mixed failure (First=Timeout, Second=Authentication):
    //    Second's org-repos cache must be evicted while First's org-repos cache stays intact.
    cx.update(|cx| {
        let mut config = Settings::global(cx).config.clone();
        config
            .github
            .accounts
            .push(buddy_core::config::GitHubAccount {
                username: "Second".into(),
                org: "team".into(),
                repo_root: None,
                usage_provider: None,
                extra: Default::default(),
            });
        Settings::replace(cx, config);
        view.update(cx, |view, cx| {
            view.set_active(true, cx);
        });
    });
    cx.run_until_parked();
    assert!(
        cache
            .get::<data::CachedRoute>(&second_repos_key, now_ms)
            .is_none(),
        "revoked Second account's cache must be evicted"
    );
    assert!(
        cache
            .get::<data::CachedRoute>(&first_repos_key, now_ms)
            .is_some(),
        "timed-out First account's unrelated org-repos cache must survive"
    );
    cx.update(|cx| {
        assert!(
            view.read(cx).data.is_none(),
            "merged PR list must still clear visible rows on mixed revocation failure"
        );
    });
}

// Test-only state access for the root shell's real status-bar mouse tests.
impl GitHubView {
    pub(crate) fn seed_status_click_page(&mut self, cx: &mut Context<Self>) {
        self.route = Route::Pulls(PrMode::NeedsReview);
        self.data = Some(PageData {
            next: Some(PageCursor::Rest(4)),
            ..Default::default()
        });
        cx.notify();
    }

    pub(crate) fn assert_status_click_reset(&self) {
        assert_eq!(self.route, Route::Pulls(PrMode::MyPrs));
        assert!(
            self.data.is_none(),
            "The retained page and its cursor must be cleared"
        );
    }
}

fn repository(name: &str) -> RepositoryRef {
    RepositoryRef::new("team", name).unwrap()
}

#[test]
fn open_activity_matches_electron_open_tab_and_org_expansion() {
    let pull = pull();
    let repo = repository("alpha");
    let user = |login: &str, tab| Route::User(login.into(), tab);
    let none = None::<GitHubOpen>;
    let view = Some(GitHubOpen::View);
    for (from, to, expected) in [
        // Electron's openTab: PR detail and its sections, repository views,
        // commits, issues, the organization and a user, each time.
        (
            Route::Pulls(PrMode::MyPrs),
            Route::Pull(pull.clone(), PullTab::Conversation),
            view,
        ),
        (
            Route::Pull(pull.clone(), PullTab::Conversation),
            Route::Pull(pull.clone(), PullTab::Files),
            view,
        ),
        (
            Route::Repositories,
            Route::Repository(repo.clone(), RepoTab::Overview),
            view,
        ),
        (
            Route::Repository(repo.clone(), RepoTab::Overview),
            Route::Repository(repo.clone(), RepoTab::Commits),
            view,
        ),
        (
            Route::Repository(repo.clone(), RepoTab::Commits),
            Route::Commit(repo.clone(), "abc123".into()),
            view,
        ),
        (
            Route::Repository(repo.clone(), RepoTab::Issues),
            Route::Issue(repo.clone(), 11),
            view,
        ),
        (Route::Members, Route::Organization, view),
        (Route::Organization, Route::Organization, view),
        (Route::Members, user("octocat", UserTab::Overview), view),
        (
            user("octocat", UserTab::Overview),
            user("hubot", UserTab::Overview),
            view,
        ),
        // Electron's user page is one page; its native tabs are sections.
        (
            user("octocat", UserTab::Overview),
            user("OctoCat", UserTab::Activity),
            none,
        ),
        // Expanding the organization's repositories is reposBrowsed only,
        // and choosing the shown list again is not another expansion.
        (
            Route::Pulls(PrMode::MyPrs),
            Route::Repositories,
            Some(GitHubOpen::RepositoryList),
        ),
        (
            Route::Repository(repo.clone(), RepoTab::Overview),
            Route::Repositories,
            Some(GitHubOpen::RepositoryList),
        ),
        (Route::Repositories, Route::Repositories, none),
        // Sidebar groups and inline PR threads in Electron.
        (Route::Organization, Route::Members, none),
        (Route::Organization, Route::Teams, none),
        (Route::Teams, Route::Team("native-team".into()), none),
        // PR lists record their own combined increment.
        (Route::Repositories, Route::Pulls(PrMode::NeedsReview), none),
    ] {
        assert_eq!(open_activity(&from, &to), expected, "{from:?} -> {to:?}");
    }

    let org_a = AccountScope::new("octocat", "org-a").unwrap();
    let org_b = AccountScope::new("octocat", "org-b").unwrap();
    assert_eq!(
        open_activity_for_account(
            Some(&org_a),
            &Route::Repositories,
            Some(&org_b),
            &Route::Repositories,
        ),
        Some(GitHubOpen::RepositoryList),
        "switching organizations on Repositories should record reposBrowsed"
    );
    assert_eq!(
        open_activity_for_account(
            Some(&org_a),
            &Route::Repositories,
            Some(&org_a),
            &Route::Repositories,
        ),
        None,
        "re-selecting the same organization's Repositories should not double count"
    );
}

#[test]
fn filter_badge_label_truncates_long_queries_and_marks_whitespace() {
    assert_eq!(format_filter_badge_label("   "), "Filtered: (whitespace)");
    assert_eq!(format_filter_badge_label(" bug "), "Filtered: \" bug \"");
    let long = "a very long pasted pull request filter string that would overflow";
    let badge = format_filter_badge_label(long);
    assert!(badge.ends_with('…'), "expected ellipsis in {badge:?}");
    assert!(
        badge.chars().count() < 40,
        "badge should stay compact, got {badge:?}"
    );
}

#[gpui_kit::test]
fn explicit_view_opens_record_each_request_but_restored_tabs_do_not(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                let entity = cx.new(|cx| GitHubView::new(window, cx));
                let repo = repository("alpha");
                let mut recorded = Vec::new();
                entity.update(cx, |view, cx| {
                    view.change_account(Some(account("First")), cx);
                    for route in [
                        Route::Repositories,
                        Route::Repositories,
                        Route::Repository(repo.clone(), RepoTab::Overview),
                        Route::Repository(repo.clone(), RepoTab::Overview),
                        Route::Repository(repo.clone(), RepoTab::Commits),
                        Route::Members,
                        Route::User("octocat".into(), UserTab::Overview),
                        Route::User("octocat".into(), UserTab::Activity),
                        Route::Organization,
                    ] {
                        view.open_with(route.clone(), cx, |open, _| recorded.push(open));
                        assert_eq!(view.route, route);
                    }
                });
                assert_eq!(
                    recorded,
                    [
                        GitHubOpen::RepositoryList,
                        GitHubOpen::View,
                        GitHubOpen::View,
                        GitHubOpen::View,
                        GitHubOpen::View,
                        GitHubOpen::View,
                    ],
                    "each Electron-equivalent open counts once, a repeated tab open included"
                );
                let destination = entity.read(cx).destination(entity.clone(), cx);
                entity.update(cx, |view, cx| view.navigate(Route::Repositories, cx));
                // No Runtime global exists in this fixture, so a restore that
                // recorded an open would panic instead of navigating.
                (destination.restore)(window, cx);
                assert_eq!(entity.read(cx).route, Route::Organization);
                entity
            })
        }))
        .unwrap();
}

fn repository_row(name: &str) -> data::Row {
    let mut row = data::Row::text(format!("team/{name}"), "Rust · 1 stars");
    row.route = Some(Route::Repository(repository(name), RepoTab::Overview));
    row
}

pub(super) fn bookmark(owner: &str, repo: &str) -> github::backend::Bookmark {
    github::backend::Bookmark {
        id: format!("{owner}/{repo}"),
        owner: owner.into(),
        repo: repo.into(),
        folder: String::new(),
    }
}

#[test]
fn bookmarked_only_lists_bookmarked_repositories_like_electron() {
    let rows = [
        repository_row("alpha"),
        repository_row("beta"),
        repository_row("gamma"),
        data::Row::text("Not a repository", "kept"),
    ];
    let bookmarks = [bookmark("Team", "Alpha"), bookmark("other", "beta")];
    assert_eq!(visible_rows(&rows, "", RepositoryFilter::All), [0, 1, 2, 3]);
    // Only this organization's bookmarks match; GitHub names ignore case.
    assert_eq!(
        visible_rows(&rows, "", RepositoryFilter::Bookmarked(Some(&bookmarks))),
        [0, 3]
    );
    assert_eq!(
        visible_rows(
            &rows,
            "gamma",
            RepositoryFilter::Bookmarked(Some(&bookmarks))
        ),
        Vec::<usize>::new()
    );
    assert_eq!(
        visible_rows(
            &rows,
            "alpha",
            RepositoryFilter::Bookmarked(Some(&bookmarks))
        ),
        [0]
    );
    // Unloaded or failed bookmarks hide every repository, as Electron's empty set does.
    assert_eq!(
        visible_rows(&rows, "", RepositoryFilter::Bookmarked(None)),
        [3]
    );
    assert_eq!(
        visible_rows(&rows, "", RepositoryFilter::Bookmarked(Some(&[]))),
        [3]
    );
}

#[gpui_kit::test]
fn bookmarked_only_toggle_persists_and_applies_only_to_the_repository_list(
    cx: &mut gpui_kit::TestAppContext,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(&path, r#"{"ui":{"showBookmarkedOnly":false,"future":7}}"#).unwrap();
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.change_account(Some(account("First")), cx);
                    view.bookmarks = Some(vec![bookmark("team", "alpha")]);
                    view.navigate(Route::Repositories, cx);
                    assert!(matches!(view.repository_filter(cx), RepositoryFilter::All));

                    view.toggle_bookmarked_only_at(Some(&path), cx);
                    assert!(Settings::global(cx).config.ui.show_bookmarked_only);
                    let saved: serde_json::Value =
                        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                    assert_eq!(saved["ui"]["showBookmarkedOnly"], true);
                    assert_eq!(saved["ui"]["future"], 7);
                    assert!(matches!(
                        view.repository_filter(cx),
                        RepositoryFilter::Bookmarked(Some([only])) if only.repo == "alpha"
                    ));
                    // The organization overview and other views are never filtered.
                    view.navigate(Route::Organization, cx);
                    assert!(matches!(view.repository_filter(cx), RepositoryFilter::All));

                    view.toggle_bookmarked_only_at(Some(&path), cx);
                    assert!(!Settings::global(cx).config.ui.show_bookmarked_only);
                    assert!(
                        !buddy_core::config::AppConfig::load_from(&path)
                            .unwrap()
                            .ui
                            .show_bookmarked_only
                    );

                    // An unreadable file is not overwritten, and the filter stays off.
                    std::fs::write(&path, "{").unwrap();
                    view.toggle_bookmarked_only_at(Some(&path), cx);
                    assert!(!Settings::global(cx).config.ui.show_bookmarked_only);
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
                    assert!(
                        view.status
                            .as_deref()
                            .is_some_and(|s| s.contains("could not be read"))
                    );
                    view
                })
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn github_view_hydrates_cached_pulls_synchronously_and_write_invalidates_account(
    cx: &mut gpui_kit::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let cache_path = dir.path().join(buddy_core::data_cache::FILE_NAME);
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let scope = account("First");
    let key = data::route_cache_key(&scope, &Route::Pulls(PrMode::MyPrs), 7).unwrap();
    let other_scope = account("Second");
    let other_key = data::route_cache_key(&other_scope, &Route::Pulls(PrMode::MyPrs), 7).unwrap();

    let pull = github::PullSummary {
        target: github::PullRef::new(github::RepositoryRef::new("team", "alpha").unwrap(), 12)
            .unwrap(),
        repo_full_name: Some("team/alpha".into()),
        repository_id: Some(77),
        title: "Cached pull request".into(),
        author: "First".into(),
        author_avatar_url: None,
        body: None,
        state: "OPEN".into(),
        created_at: "2026-12-01T00:00:00Z".into(),
        updated_at: "2026-12-02T00:00:00Z".into(),
        merged_at: None,
        head_branch: "feat".into(),
        base_branch: "main".into(),
        head_sha: "a".repeat(40),
        draft: false,
        i_approved: false,
        approval_count: Some(1),
        assignee_count: Some(2),
        labels: Vec::new(),
        review_decision: Some("APPROVED".into()),
        thread_count: 0,
        threads_resolved: Some(0),
        threads_unresolved: Some(0),
        changed_files: 2,
        assignees: Vec::new(),
        requested_reviewers: Vec::new(),
        latest_reviews: Vec::new(),
        commit_count: None,
        comment_count: None,
        closing_issues: Vec::new(),
    };
    let seeded = buddy_core::data_cache::CachedGitHubRoute::MergedPulls {
        mode: PrMode::MyPrs,
        items: vec![github::AccountPull {
            account: scope.clone(),
            pull,
        }],
        truncated: false,
    };

    let seed_cache = buddy_core::data_cache::DataCache::open(Some(cache_path.clone()), now_ms);
    let generation = seed_cache.clear_generation();
    seed_cache
        .put(generation, &key, &seeded, now_ms - 30_000)
        .unwrap()
        .commit()
        .unwrap();
    seed_cache
        .put(generation, &other_key, &seeded, now_ms - 30_000)
        .unwrap()
        .commit()
        .unwrap();

    // Reopen from disk as main.rs does before first render.
    let cache = Arc::new(buddy_core::data_cache::DataCache::open(
        Some(cache_path.clone()),
        now_ms,
    ));
    let clients = GitHubClients::default();
    let mut config = buddy_core::config::AppConfig::default();
    config
        .github
        .accounts
        .push(buddy_core::config::GitHubAccount {
            username: "First".into(),
            org: "team".into(),
            repo_root: None,
            usage_provider: None,
            extra: Default::default(),
        });
    config.pr.recently_merged_days = 7.0;

    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config));
            crate::data_cache::install_for_test(cache.clone(), None, clients, cx);
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(move |cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.change_account(Some(scope.clone()), cx);
                    // Synchronously hydrated before any network read starts.
                    let hydrated = view.data.as_ref().expect("cached PR list should hydrate");
                    assert_eq!(hydrated.rows.len(), 1);
                    assert_eq!(hydrated.rows[0].title, "#12 Cached pull request");
                    assert!(
                        hydrated.next.is_none(),
                        "cached first page must not expose a stale Load more cursor"
                    );
                    assert!(view.data_from_disk_cache);

                    // Write invalidation on First removes First's disk cache, preserving Second.
                    view.clients.for_account(scope.clone()).invalidate();
                    assert!(cache.get::<data::CachedRoute>(&key, now_ms).is_none());
                    assert!(cache.get::<data::CachedRoute>(&other_key, now_ms).is_some());

                    // Re-seed First and verify Denied and NotFound (404) both hide hydrated rows.
                    for error in [GitHubError::Denied, GitHubError::NotFound] {
                        let fresh_gen = cache.clear_generation();
                        let _ = cache.put(fresh_gen, &key, &seeded, now_ms);
                        view.data = None;
                        view.hydrate_from_cache(cx);
                        assert!(view.data.is_some());
                        let ticket = view.selection.begin().unwrap();
                        view.receive_load(
                            LoadContext {
                                ticket,
                                force: false,
                                more: false,
                                write_key: None,
                                can_unlock: true,
                            },
                            Err(error),
                        );
                        assert!(
                            view.data.is_none(),
                            "cached private rows must be hidden when access is revoked or 404"
                        );
                        assert!(!view.data_from_disk_cache);
                        assert!(view.mode_badges.is_empty());
                    }
                    view
                })
            })
        }))
        .unwrap();
}

#[gpui_kit::test]
fn leaving_github_mid_refresh_after_auth_failure_clears_retained_rows_on_return(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MidRefreshAuthFixture {
        fail_first: AtomicBool,
        second_gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
        first_failed_tx: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
    }

    impl github::Transport for MidRefreshAuthFixture {
        fn request<'a>(
            &'a self,
            account: &'a AccountScope,
            request: github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                if account.username() == "First" && self.fail_first.load(Ordering::SeqCst) {
                    if let Some(tx) = self.first_failed_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    return Err(GitHubError::Authentication);
                }
                if account.username() == "Second" && self.fail_first.load(Ordering::SeqCst) {
                    let rx = self.second_gate.lock().unwrap().take();
                    if let Some(rx) = rx {
                        let _ = rx.await;
                    }
                }
                if request.path.starts_with("/users/") {
                    return Ok(github::ApiResponse {
                        status: 200,
                        headers: std::collections::BTreeMap::new(),
                        body: serde_json::json!({"type": "Organization"}),
                    });
                }
                let (repo, number, title) = if account.username() == "First" {
                    ("team/first-private", 1, "First private PR")
                } else {
                    ("team/second-public", 2, "Second PR")
                };
                Ok(github::ApiResponse {
                    status: 200,
                    headers: std::collections::BTreeMap::new(),
                    body: serde_json::json!({
                        "data": {
                            "search": {
                                "issueCount": 1,
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": [{
                                    "number": number,
                                    "title": title,
                                    "state": "OPEN",
                                    "createdAt": "2026-10-15T12:00:00Z",
                                    "updatedAt": format!("2026-10-15T12:0{number}:00Z"),
                                    "mergedAt": null,
                                    "headRefName": "feature",
                                    "baseRefName": "main",
                                    "headRefOid": "1111111111111111111111111111111111111111",
                                    "changedFiles": 1,
                                    "isDraft": false,
                                    "reviewDecision": null,
                                    "author": {"login": "fixture-author"},
                                    "repository": {"nameWithOwner": repo, "databaseId": 100 + number},
                                    "latestOpinion": {"nodes": []},
                                    "reviewThreads": {"totalCount": 0}
                                }]
                            }
                        }
                    }),
                })
            })
        }
    }

    let (second_tx, second_rx) = futures::channel::oneshot::channel();
    let (first_failed_tx, first_failed_rx) = futures::channel::oneshot::channel();
    let transport = Arc::new(MidRefreshAuthFixture {
        fail_first: AtomicBool::new(false),
        second_gate: Mutex::new(Some(second_rx)),
        first_failed_tx: Mutex::new(Some(first_failed_tx)),
    });
    let fixture = transport.clone();

    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            let mut config = Settings::global(cx).config.clone();
            config.pr.auto_refresh = false;
            Settings::replace(cx, config);
            cx.set_global(crate::runtime::Runtime::for_test(
                cx.background_executor().clone(),
            ));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.clients = GitHubClients::with_transport(fixture);
                    view.set_active(true, cx);
                    view
                })
            })
        }))
        .unwrap();

    cx.run_until_parked();
    cx.update(|cx| {
        let rows = &view.read(cx).data.as_ref().unwrap().rows;
        assert_eq!(rows.len(), 2, "initial load shows both accounts");
    });

    // Now First loses auth while Second stalls during refresh, and the user leaves GitHub.
    transport.fail_first.store(true, Ordering::SeqCst);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.load(true, false, cx);
        });
    });
    cx.foreground_executor()
        .clone()
        .block_test(first_failed_rx)
        .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        view.update(cx, |view, cx| {
            // Abort the in-flight batch before Second responds.
            view.set_active(false, cx);
            assert!(
                view.clients.revocation_generation() > view.seen_revocation_generation,
                "client must have recorded First's mid-refresh revocation"
            );
        });
    });
    drop(second_tx);

    // Returning to GitHub must immediately drop stale rows and force a clean reload.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.set_active(true, cx);
            assert!(
                view.data.is_none(),
                "stale rows must be cleared immediately when returning after a mid-refresh revocation"
            );
            assert!(view.loading);
        });
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let data = view.read(cx).data.as_ref().expect("reloaded list shown");
        assert_eq!(data.rows.len(), 1);
        assert_eq!(data.rows[0].title, "#2 Second PR");
        assert!(!view.read(cx).loading);
    });

    // Also verify reopening via set_active(true) while already active and loading
    // after a mid-refresh revocation cancels the old read and never sticks loading.
    let (second_tx2, second_rx2) = futures::channel::oneshot::channel();
    let (first_failed_tx2, first_failed_rx2) = futures::channel::oneshot::channel();
    *transport.second_gate.lock().unwrap() = Some(second_rx2);
    *transport.first_failed_tx.lock().unwrap() = Some(first_failed_tx2);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.load(true, false, cx);
        });
    });
    cx.foreground_executor()
        .clone()
        .block_test(first_failed_rx2)
        .unwrap();
    cx.run_until_parked();
    drop(second_tx2);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert!(view.active && view.loading);
            view.set_active(true, cx);
            assert!(view.loading, "replacement load should start cleanly");
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let view_ref = view.read(cx);
        assert!(
            !view_ref.loading,
            "reopening active list during revocation must never stick loading=true"
        );
        let data = view_ref.data.as_ref().expect("replacement load completed");
        assert_eq!(data.rows.len(), 1);
        assert_eq!(data.rows[0].title, "#2 Second PR");
    });
}

#[gpui_kit::test]
fn concurrent_revocation_during_merged_refresh_discards_pre_revocation_rows_and_reloads(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ConcurrentRevocationFixture {
        fail_first: AtomicBool,
        gate_second: AtomicBool,
        second_gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
        first_succeeded_tx: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
    }

    impl github::Transport for ConcurrentRevocationFixture {
        fn request<'a>(
            &'a self,
            account: &'a AccountScope,
            request: github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                if account.username() == "First" && self.fail_first.load(Ordering::SeqCst) {
                    return Err(GitHubError::Authentication);
                }
                if account.username() == "Second" && self.gate_second.load(Ordering::SeqCst) {
                    let rx = self.second_gate.lock().unwrap().take();
                    if let Some(rx) = rx {
                        let _ = rx.await;
                    }
                }
                if request.path.starts_with("/users/") {
                    return Ok(github::ApiResponse {
                        status: 200,
                        headers: std::collections::BTreeMap::new(),
                        body: serde_json::json!({"type": "Organization"}),
                    });
                }
                let (repo, number, title) = if account.username() == "First" {
                    if self.gate_second.load(Ordering::SeqCst)
                        && let Some(tx) = self.first_succeeded_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                    ("team/first-private", 1, "First private PR")
                } else {
                    ("team/second-public", 2, "Second PR")
                };
                Ok(github::ApiResponse {
                    status: 200,
                    headers: std::collections::BTreeMap::new(),
                    body: serde_json::json!({
                        "data": {
                            "search": {
                                "issueCount": 1,
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": [{
                                    "number": number,
                                    "title": title,
                                    "state": "OPEN",
                                    "createdAt": "2026-10-15T12:00:00Z",
                                    "updatedAt": format!("2026-10-15T12:0{number}:00Z"),
                                    "mergedAt": null,
                                    "headRefName": "feature",
                                    "baseRefName": "main",
                                    "headRefOid": "1111111111111111111111111111111111111111",
                                    "changedFiles": 1,
                                    "isDraft": false,
                                    "reviewDecision": null,
                                    "author": {"login": "fixture-author"},
                                    "repository": {"nameWithOwner": repo, "databaseId": 100 + number},
                                    "latestOpinion": {"nodes": []},
                                    "reviewThreads": {"totalCount": 0}
                                }]
                            }
                        }
                    }),
                })
            })
        }
    }

    let (second_tx, second_rx) = futures::channel::oneshot::channel();
    let (first_done_tx, first_done_rx) = futures::channel::oneshot::channel();
    let transport = Arc::new(ConcurrentRevocationFixture {
        fail_first: AtomicBool::new(false),
        gate_second: AtomicBool::new(false),
        second_gate: Mutex::new(Some(second_rx)),
        first_succeeded_tx: Mutex::new(Some(first_done_tx)),
    });
    let fixture = transport.clone();

    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            cx.set_global(crate::runtime::Runtime::for_test(
                cx.background_executor().clone(),
            ));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.clients = GitHubClients::with_transport(fixture);
                    view.set_active(true, cx);
                    view
                })
            })
        }))
        .unwrap();

    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(view.read(cx).data.as_ref().unwrap().rows.len(), 2);
    });

    // Start a refresh where First succeeds before Second is released.
    transport.gate_second.store(true, Ordering::SeqCst);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.load(true, false, cx);
        });
    });
    cx.foreground_executor()
        .clone()
        .block_test(first_done_rx)
        .unwrap();

    // While Second is still in flight, a separate action (e.g. Address Comments)
    // hits 401 on First, recording a revocation after First already succeeded in the refresh.
    transport.fail_first.store(true, Ordering::SeqCst);
    let first_client = cx.update(|cx| view.read(cx).clients.for_account(account("First")));
    let auth_err = cx
        .foreground_executor()
        .clone()
        .block_test(
            first_client.request(github::ApiRequest::get("/repos/team/first-private"), true),
        )
        .err();
    assert_eq!(auth_err, Some(GitHubError::Authentication));

    // Now release Second so the pre-revocation batch completes.
    transport.gate_second.store(false, Ordering::SeqCst);
    let _ = second_tx.send(());
    cx.run_until_parked();

    cx.update(|cx| {
        let view_ref = view.read(cx);
        assert!(!view_ref.loading);
        let data = view_ref
            .data
            .as_ref()
            .expect("post-revocation reload shown");
        assert_eq!(
            data.rows.len(),
            1,
            "pre-revocation First rows must never be installed after concurrent 401"
        );
        assert_eq!(data.rows[0].title, "#2 Second PR");
    });
}

#[gpui_kit::test]
fn sidebar_order_prefetched_badges_and_explicit_open_vs_restore_mark_seen(
    cx: &mut gpui_kit::TestAppContext,
) {
    use buddy_core::data_cache::{
        CachedGitHubRoute, DataCache, merged_pulls_cache_key, seen_prs_cache_key,
    };

    let dir = tempfile::tempdir().unwrap();
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let cache = Arc::new(DataCache::open(
        Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
        now_ms,
    ));
    let first = account("First");
    let second = account("Second");
    let keys = vec![first.key(), second.key()];
    let generation = cache.clear_generation();

    let make_pull = |number: u64, title: &str| github::PullSummary {
        target: PullRef {
            repository: RepositoryRef::new("team", "demo").unwrap(),
            number,
        },
        repo_full_name: Some("team/demo".into()),
        repository_id: Some(100 + number),
        title: title.into(),
        body: None,
        state: "OPEN".into(),
        author: "alice".into(),
        author_avatar_url: None,
        draft: false,
        head_branch: "feature".into(),
        base_branch: "main".into(),
        head_sha: "1111111111111111111111111111111111111111".into(),
        review_decision: None,
        i_approved: false,
        approval_count: None,
        assignee_count: None,
        labels: Vec::new(),
        changed_files: 1,
        thread_count: 0,
        threads_resolved: None,
        threads_unresolved: None,
        created_at: "2026-10-15T12:00:00Z".into(),
        updated_at: "2026-10-15T12:05:00Z".into(),
        merged_at: None,
        assignees: Vec::new(),
        requested_reviewers: Vec::new(),
        latest_reviews: Vec::new(),
        commit_count: None,
        comment_count: None,
        closing_issues: Vec::new(),
    };

    let pr1 = make_pull(1, "Seen PR");
    let pr2 = make_pull(2, "Brand New PR");
    let pr1_url = pr1.target.web_url();
    let pr2_url = pr2.target.web_url();

    for (mode, items) in [
        (
            PrMode::MyPrs,
            vec![
                github::AccountPull {
                    account: first.clone(),
                    pull: pr1.clone(),
                },
                github::AccountPull {
                    account: second.clone(),
                    pull: pr2.clone(),
                },
            ],
        ),
        (PrMode::NeedsReview, Vec::new()),
        (PrMode::NeedANudge, Vec::new()),
        (PrMode::RecentlyMerged, Vec::new()),
    ] {
        let key = merged_pulls_cache_key(&keys, mode.key(), 7);
        cache
            .put(
                generation,
                &key,
                &CachedGitHubRoute::MergedPulls {
                    mode,
                    items,
                    truncated: false,
                },
                now_ms,
            )
            .unwrap()
            .commit()
            .unwrap();
    }
    let seen_key = seen_prs_cache_key(&keys, PrMode::MyPrs.key());
    cache
        .put(generation, &seen_key, &vec![pr1_url.clone()], now_ms)
        .unwrap()
        .commit()
        .unwrap();

    let prefetch = cx.update(|cx| {
        setup(cx);
        let mut config = Settings::global(cx).config.clone();
        config.pr.recently_merged_days = 7.0;
        Settings::replace(cx, config);
        cx.set_global(crate::runtime::Runtime::for_test(
            cx.background_executor().clone(),
        ));
        cx.new(|cx| {
            crate::github_prefetch::GitHubPrefetch::with_test_deps(
                GitHubClients::default(),
                Some(cache.clone()),
                true,
                cx,
            )
        })
    });
    let prefetch_for_view = prefetch.clone();
    let (window_handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.set_prefetch(prefetch_for_view.clone(), cx);
                    view
                })
            })
        }))
        .unwrap();

    let links = cx.update(|cx| view.read(cx).sidebar(view.clone(), cx));
    let labels: Vec<&str> = links
        .iter()
        .map(|link| link.destination.label.as_str())
        .collect();
    assert_eq!(
        labels,
        vec!["My PRs", "Needs Review", "Needs a nudge", "Recently Merged"],
        "sidebar order must match Electron's useSidebarPRTree.ts"
    );
    let my_prs_badge = links[0]
        .destination
        .badge
        .as_ref()
        .expect("prefetched My PRs badge present before opening GitHub");
    assert_eq!(my_prs_badge.count, 2);
    assert_eq!(my_prs_badge.unseen, 1);
    assert!(my_prs_badge.progress.is_some());
    assert!(my_prs_badge.tooltip.contains("Next in"));

    // Restoring the Destination must NOT mark PRs as seen.
    let dest = links[0].destination.clone();
    cx.update(|cx| {
        window_handle
            .update(cx, |_, window, cx| (dest.restore)(window, cx))
            .unwrap();
    });
    cx.update(|cx| {
        assert_eq!(
            prefetch.read(cx).mode_badge(PrMode::MyPrs).unwrap().unseen,
            1,
            "Destination.restore must never clear unseen badge"
        );
    });

    // Explicit open via open_pr_list_with clears the sidebar unseen badge while
    // retaining the "New" row highlight for the newly opened list.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.open_pr_list_with(PrMode::MyPrs, cx, |_, _| {});
        });
    });
    cx.update(|cx| {
        assert_eq!(
            prefetch.read(cx).mode_badge(PrMode::MyPrs).unwrap().unseen,
            0
        );
        let view_ref = view.read(cx);
        assert!(view_ref.is_pull_unseen(&pr2_url, cx));
        assert!(!view_ref.is_pull_unseen(&pr1_url, cx));
    });

    // Reopening the same list clears the in-view "New" highlight.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.open_pr_list_with(PrMode::MyPrs, cx, |_, _| {});
        });
    });
    cx.update(|cx| {
        assert!(!view.read(cx).is_pull_unseen(&pr2_url, cx));
    });
}

#[gpui_kit::test]
fn user_activity_hydrates_from_disk_cache(cx: &mut gpui_kit::TestAppContext) {
    use buddy_core::data_cache::{CachedGitHubRoute, DataCache, user_activity_cache_key};

    let dir = tempfile::tempdir().unwrap();
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let cache = Arc::new(DataCache::open(
        Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
        now_ms,
    ));
    let first = account("First");
    let activity_key = user_activity_cache_key(&first.key(), "octocat");
    cache
        .put(
            cache.clear_generation(),
            &activity_key,
            &CachedGitHubRoute::UserActivity {
                page: github::Page {
                    items: vec![github::UserEvent {
                        id: "ev-42".into(),
                        kind: "PushEvent".into(),
                        action: None,
                        repository: RepositoryRef::new("team", "demo").unwrap(),
                        created_at: "2026-10-15T12:00:00Z".into(),
                        title: "Pushed cached commit".into(),
                        url: Some("https://github.com/team/demo".into()),
                    }],
                    next: None,
                    truncated: false,
                },
            },
            now_ms,
        )
        .unwrap()
        .commit()
        .unwrap();

    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            crate::data_cache::install_for_test(cache.clone(), None, GitHubClients::default(), cx);
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.account = Some(first.clone());
                    view.route = Route::User("octocat".into(), UserTab::Activity);
                    view.hydrate_from_cache(cx);
                    view
                })
            })
        }))
        .unwrap();

    cx.update(|cx| {
        let view_ref = view.read(cx);
        assert!(view_ref.data_from_disk_cache);
        let page = view_ref.data.as_ref().expect("user activity hydrated");
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].body.as_deref(), Some("Pushed cached commit"));
    });
}

#[gpui_kit::test]
fn repo_counts_hydrates_on_repository_overview(cx: &mut gpui_kit::TestAppContext) {
    use buddy_core::data_cache::{CachedRepoCounts, DataCache, repo_counts_cache_key};

    let dir = tempfile::tempdir().unwrap();
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let cache = Arc::new(DataCache::open(
        Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
        now_ms,
    ));
    let first = account("First");
    let repo = RepositoryRef::new("team", "demo").unwrap();
    let counts_key = repo_counts_cache_key(&first.key(), &repo.full_name());
    cache
        .put(
            cache.clear_generation(),
            &counts_key,
            &CachedRepoCounts {
                open_issues: Some(4),
                open_prs: Some(2),
            },
            now_ms,
        )
        .unwrap()
        .commit()
        .unwrap();

    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            crate::data_cache::install_for_test(cache.clone(), None, GitHubClients::default(), cx);
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.account = Some(first.clone());
                    view.route = Route::Repository(repo.clone(), RepoTab::Overview);
                    view.hydrate_from_cache(cx);
                    view
                })
            })
        }))
        .unwrap();

    cx.update(|cx| {
        let view_ref = view.read(cx);
        assert!(view_ref.data_from_disk_cache);
        let page = view_ref.data.as_ref().expect("repo counts hydrated");
        assert_eq!(page.title, "team/demo");
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].detail, "4 open issues · 2 open PRs");
    });
}

#[gpui_kit::test]
fn background_revocation_purges_github_view_rows_badges_and_unseen_immediately(
    cx: &mut gpui_kit::TestAppContext,
) {
    use buddy_core::data_cache::DataCache;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct BgRevokeFixture {
        revoke_repos: AtomicBool,
    }

    impl github::Transport for BgRevokeFixture {
        fn request<'a>(
            &'a self,
            _account: &'a AccountScope,
            request: github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                if request.path.starts_with("/users/") {
                    return Ok(github::ApiResponse {
                        status: 200,
                        headers: std::collections::BTreeMap::new(),
                        body: serde_json::json!({"type": "Organization"}),
                    });
                }
                if request.path.contains("/repos") {
                    if self.revoke_repos.load(Ordering::SeqCst) {
                        return Err(GitHubError::Authentication);
                    }
                    return Ok(github::ApiResponse {
                        status: 200,
                        headers: std::collections::BTreeMap::new(),
                        body: serde_json::json!([]),
                    });
                }
                if self.revoke_repos.load(Ordering::SeqCst) {
                    return Err(GitHubError::Authentication);
                }
                Ok(github::ApiResponse {
                    status: 200,
                    headers: std::collections::BTreeMap::new(),
                    body: serde_json::json!({
                        "data": {
                            "search": {
                                "issueCount": 1,
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": [{
                                    "number": 5,
                                    "title": "Private PR",
                                    "state": "OPEN",
                                    "createdAt": "2026-10-15T12:00:00Z",
                                    "updatedAt": "2026-10-15T12:05:00Z",
                                    "mergedAt": "2026-10-15T12:00:00Z",
                                    "headRefName": "feature",
                                    "baseRefName": "main",
                                    "headRefOid": "1111111111111111111111111111111111111111",
                                    "changedFiles": 1,
                                    "isDraft": false,
                                    "reviewDecision": null,
                                    "author": {"login": "First"},
                                    "repository": {"nameWithOwner": "team/private", "databaseId": 105},
                                    "latestOpinion": {"nodes": []},
                                    "reviewThreads": {"totalCount": 0}
                                }]
                            }
                        }
                    }),
                })
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let cache = Arc::new(DataCache::open(
        Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
        now_ms,
    ));
    let fixture = Arc::new(BgRevokeFixture {
        revoke_repos: AtomicBool::new(false),
    });
    let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

    let prefetch = cx.update(|cx| {
        setup(cx);
        let mut config = Settings::global(cx).config.clone();
        config.github.accounts.truncate(1);
        Settings::replace(cx, config);
        crate::data_cache::install_for_test(cache.clone(), None, clients.clone(), cx);
        cx.set_global(crate::runtime::Runtime::for_test(
            cx.background_executor().clone(),
        ));
        cx.new(|cx| {
            crate::github_prefetch::GitHubPrefetch::with_test_deps(
                clients.clone(),
                Some(cache.clone()),
                false,
                cx,
            )
        })
    });
    let prefetch_for_view = prefetch.clone();
    let clients_for_view = clients.clone();
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.clients = clients_for_view;
                    view.set_prefetch(prefetch_for_view, cx);
                    view.set_active(true, cx);
                    view
                })
            })
        }))
        .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        view.update(cx, |view, _| {
            let mut unseen = HashSet::new();
            unseen.insert("https://github.com/team/private/pull/5".into());
            view.active_unseen = Some((PrMode::MyPrs, unseen));
        });
        assert_eq!(view.read(cx).data.as_ref().unwrap().rows.len(), 1);
    });

    // Background prefetch hits 401; GitHubView must immediately clear retained private state.
    fixture.revoke_repos.store(true, Ordering::SeqCst);
    cx.update(|cx| {
        prefetch.update(cx, |prefetch, cx| prefetch.refresh(true, cx));
    });
    cx.run_until_parked();

    cx.update(|cx| {
        let view_ref = view.read(cx);
        assert!(
            view_ref.data.is_none(),
            "background revocation must purge private rows from GitHubView"
        );
        assert!(view_ref.mode_badges.is_empty());
        assert!(view_ref.active_unseen.is_none());
        assert!(prefetch.read(cx).mode_badge(PrMode::MyPrs).is_none());
    });
}

#[gpui_kit::test]
fn foreground_load_coalesces_with_inflight_background_prefetch(cx: &mut gpui_kit::TestAppContext) {
    use buddy_core::data_cache::DataCache;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CoalesceFixture {
        my_prs_gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
        my_prs_started: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
        my_prs_calls: AtomicUsize,
    }

    impl github::Transport for CoalesceFixture {
        fn request<'a>(
            &'a self,
            _account: &'a AccountScope,
            request: github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                if request.path.starts_with("/users/") {
                    return Ok(github::ApiResponse {
                        status: 200,
                        headers: std::collections::BTreeMap::new(),
                        body: serde_json::json!({"type": "Organization"}),
                    });
                }
                if request.path.contains("/repos") {
                    return Ok(github::ApiResponse {
                        status: 200,
                        headers: std::collections::BTreeMap::new(),
                        body: serde_json::json!([]),
                    });
                }
                let is_my_prs = request.body.as_ref().is_some_and(|b| {
                    let s = b.to_string();
                    s.contains("author:First")
                        && !s.contains("-author:")
                        && !s.contains("is:merged")
                        && !s.contains("reviewed-by:")
                });
                if is_my_prs {
                    self.my_prs_calls.fetch_add(1, Ordering::SeqCst);
                    if let Some(tx) = self.my_prs_started.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let rx = self.my_prs_gate.lock().unwrap().take();
                    if let Some(rx) = rx {
                        let _ = rx.await;
                    }
                }
                Ok(github::ApiResponse {
                    status: 200,
                    headers: std::collections::BTreeMap::new(),
                    body: serde_json::json!({
                        "data": {
                            "search": {
                                "issueCount": 1,
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": [{
                                    "number": 7,
                                    "title": "Coalesced PR",
                                    "state": "OPEN",
                                    "createdAt": "2026-10-15T12:00:00Z",
                                    "updatedAt": "2026-10-15T12:07:00Z",
                                    "mergedAt": "2026-10-15T12:00:00Z",
                                    "headRefName": "feature",
                                    "baseRefName": "main",
                                    "headRefOid": "1111111111111111111111111111111111111111",
                                    "changedFiles": 1,
                                    "isDraft": false,
                                    "reviewDecision": null,
                                    "author": {"login": "First"},
                                    "repository": {"nameWithOwner": "team/demo", "databaseId": 107},
                                    "latestOpinion": {"nodes": []},
                                    "reviewThreads": {"totalCount": 0}
                                }]
                            }
                        }
                    }),
                })
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let now_ms = jiff::Timestamp::now().as_millisecond();
    let cache = Arc::new(DataCache::open(
        Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
        now_ms,
    ));
    let (gate_tx, gate_rx) = futures::channel::oneshot::channel();
    let (started_tx, started_rx) = futures::channel::oneshot::channel();
    let fixture = Arc::new(CoalesceFixture {
        my_prs_gate: Mutex::new(Some(gate_rx)),
        my_prs_started: Mutex::new(Some(started_tx)),
        my_prs_calls: AtomicUsize::new(0),
    });
    let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

    let prefetch = cx.update(|cx| {
        setup(cx);
        let mut config = Settings::global(cx).config.clone();
        config.github.accounts.truncate(1);
        Settings::replace(cx, config);
        crate::data_cache::install_for_test(cache.clone(), None, clients.clone(), cx);
        cx.set_global(crate::runtime::Runtime::for_test(
            cx.background_executor().clone(),
        ));
        let entity = cx.new(|cx| {
            crate::github_prefetch::GitHubPrefetch::with_test_deps(
                clients.clone(),
                Some(cache.clone()),
                false,
                cx,
            )
        });
        entity.update(cx, |p, cx| p.refresh(false, cx));
        entity
    });
    cx.foreground_executor()
        .clone()
        .block_test(started_rx)
        .unwrap();

    // Open GitHubView while MyPrs background prefetch is still in flight.
    let prefetch_for_view = prefetch.clone();
    let clients_for_view = clients.clone();
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.clients = clients_for_view;
                    view.set_prefetch(prefetch_for_view, cx);
                    view.set_active(true, cx);
                    view
                })
            })
        }))
        .unwrap();

    assert_eq!(
        fixture.my_prs_calls.load(Ordering::SeqCst),
        1,
        "foreground open must coalesce with the in-flight background prefetch"
    );
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).coalesced_route,
            Some(Route::Pulls(PrMode::MyPrs))
        );
    });

    let _ = gate_tx.send(());
    cx.run_until_parked();

    cx.update(|cx| {
        let view_ref = view.read(cx);
        assert!(!view_ref.loading);
        assert!(!view_ref.data_from_disk_cache);
        let data = view_ref.data.as_ref().expect("coalesced PR list hydrated");
        assert_eq!(data.rows.len(), 1);
        assert_eq!(data.rows[0].title, "#7 Coalesced PR");
        assert_eq!(fixture.my_prs_calls.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn route_tab_labels_match_electron_before_data_loads() {
    let scope = AccountScope::new("HemSoft", "HemSoft-Dev").unwrap();
    let repo = RepositoryRef::parse("hemsoft-dev/hs-buddy").unwrap();
    let pull = PullRef::new(repo.clone(), 42).unwrap();

    assert_eq!(
        route_tab_label(&Route::Pulls(PrMode::MyPrs), Some(&scope)),
        "My PRs"
    );
    assert_eq!(
        route_tab_label(&Route::Organization, Some(&scope)),
        "HemSoft-Dev Overview"
    );
    assert_eq!(
        route_tab_label(
            &Route::User("octocat".into(), UserTab::Overview),
            Some(&scope)
        ),
        "HemSoft-Dev · octocat"
    );
    assert_eq!(
        route_tab_label(
            &Route::Repository(repo.clone(), RepoTab::Overview),
            Some(&scope)
        ),
        "hs-buddy"
    );
    assert_eq!(
        route_tab_label(
            &Route::Repository(repo.clone(), RepoTab::Commits),
            Some(&scope)
        ),
        "hs-buddy Commits"
    );
    assert_eq!(
        route_tab_label(
            &Route::Repository(repo.clone(), RepoTab::Issues),
            Some(&scope)
        ),
        "hs-buddy Issues"
    );
    assert_eq!(
        route_tab_label(
            &Route::Repository(repo.clone(), RepoTab::ClosedIssues),
            Some(&scope)
        ),
        "hs-buddy Closed Issues"
    );
    assert_eq!(
        route_tab_label(
            &Route::Repository(repo.clone(), RepoTab::Pulls),
            Some(&scope)
        ),
        "hs-buddy PRs"
    );
    assert_eq!(
        route_tab_label(
            &Route::Repository(repo.clone(), RepoTab::ClosedPulls),
            Some(&scope)
        ),
        "hs-buddy Closed PRs"
    );
    assert_eq!(
        route_tab_label(
            &Route::Commit(repo.clone(), "abcdef1234567890".into()),
            Some(&scope)
        ),
        "hs-buddy · abcdef1"
    );
    assert_eq!(
        route_tab_label(&Route::Issue(repo, 11), Some(&scope)),
        "hs-buddy · #11"
    );
    assert_eq!(
        route_tab_label(
            &Route::Pull(pull.clone(), PullTab::Conversation),
            Some(&scope)
        ),
        "#42 hs-buddy"
    );
    assert_eq!(
        route_tab_label(&Route::Pull(pull.clone(), PullTab::Checks), Some(&scope)),
        "#42 hs-buddy · Checks"
    );
    assert_eq!(
        route_tab_label(&Route::Pull(pull.clone(), PullTab::Files), Some(&scope)),
        "#42 hs-buddy · Files"
    );
    assert_eq!(
        route_tab_label(&Route::Pull(pull, PullTab::AiReviews), Some(&scope)),
        "#42 hs-buddy · AI Reviews"
    );
}

#[gpui_kit::test]
fn repo_pull_and_issue_lists_share_per_repo_view_modes(cx: &mut gpui_kit::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir.path().join("config.json");
    std::fs::write(&config_file, "{}").unwrap();
    let repo = RepositoryRef::parse("HemSoft-Dev/HS-Buddy").unwrap();
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            let mut config = buddy_core::config::AppConfig::default();
            config
                .github
                .accounts
                .push(buddy_core::config::GitHubAccount {
                    username: "HemSoft".into(),
                    org: "HemSoft-Dev".into(),
                    repo_root: None,
                    usage_provider: None,
                    extra: Default::default(),
                });
            cx.set_global(Settings::new(config));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| GitHubView::new(window, cx))
            })
        }))
        .unwrap();

    cx.update(|cx| {
        view.update(cx, |this, cx| {
            this.route = Route::Repository(repo.clone(), RepoTab::Pulls);
            this.data = Some(PageData {
                repo_display_name: Some("HemSoft-Dev/HS-Buddy".into()),
                ..Default::default()
            });
            this.remember_repo_display_names();
            assert!(this.supports_view_mode());
            this.choose_view_at(ViewMode::List, Some(&config_file), cx);
            assert_eq!(this.view_mode, ViewMode::List);
            assert!(this.shows_table());

            // Switching to an empty Closed PRs tab clears `data` yet retains exact-case key.
            this.data = None;
            this.route = Route::Repository(repo.clone(), RepoTab::ClosedPulls);
            assert_eq!(
                this.current_view_mode_key().as_deref(),
                Some("repo-prs-HemSoft-Dev-HS-Buddy")
            );
            assert_eq!(
                github::backend::view_mode_for_key(
                    &Settings::global(cx).config,
                    "repo-prs-HemSoft-Dev-HS-Buddy"
                ),
                Some(ViewMode::List)
            );

            // Issues tabs also retain the exact-case `repo-issues-HemSoft-Dev-HS-Buddy` key.
            this.route = Route::Repository(repo.clone(), RepoTab::Issues);
            this.choose_view_at(ViewMode::List, Some(&config_file), cx);
            this.route = Route::Repository(repo, RepoTab::ClosedIssues);
            assert_eq!(
                this.current_view_mode_key().as_deref(),
                Some("repo-issues-HemSoft-Dev-HS-Buddy")
            );
            assert_eq!(
                github::backend::view_mode_for_key(
                    &Settings::global(cx).config,
                    "repo-issues-HemSoft-Dev-HS-Buddy"
                ),
                Some(ViewMode::List)
            );
        });
    });
}

#[gpui_kit::test]
fn keyboard_shortcuts_prepare_comment_or_inline_reply_and_escape_cancels(
    cx: &mut gpui_kit::TestAppContext,
) {
    let transport = Arc::new(WriteFixture::default());
    let view = write_fixture_view(cx, transport);

    cx.update(|cx| {
        let window = cx.windows()[0];
        window
            .update(cx, |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.draft.update(cx, |input, cx| {
                        input.set_value("Shortcut comment", window, cx)
                    });
                    let ctrl_enter = gpui_kit::KeyDownEvent {
                        keystroke: gpui_kit::Keystroke {
                            modifiers: gpui_kit::Modifiers::control(),
                            key: "enter".into(),
                            key_char: None,
                        },
                        is_held: false,
                        prefer_character_input: false,
                    };
                    this.handle_key_down(&ctrl_enter, cx);
                    assert!(matches!(
                        this.pending.as_ref().map(|p| p.action()),
                        Some(WriteAction::Comment { body, .. }) if body == "Shortcut comment"
                    ));

                    // Escape cancels pending confirmation.
                    let escape = gpui_kit::KeyDownEvent {
                        keystroke: gpui_kit::Keystroke {
                            modifiers: gpui_kit::Modifiers::default(),
                            key: "escape".into(),
                            key_char: None,
                        },
                        is_held: false,
                        prefer_character_input: false,
                    };
                    this.handle_key_down(&escape, cx);
                    assert!(this.pending.is_none());

                    // Escape also closes nudge editing when no confirmation is open.
                    this.nudge_editing = true;
                    this.handle_key_down(&escape, cx);
                    assert!(!this.nudge_editing);
                });
            })
            .unwrap();
    });
}

#[gpui_kit::test]
fn issue_detail_renders_markdown_body_and_comments_and_keeps_assistant_context(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

    struct IssueMarkdownFixture;
    impl github::Transport for IssueMarkdownFixture {
        fn request<'a>(
            &'a self,
            _: &'a AccountScope,
            request: github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let body = match request.path.as_str() {
                    "/repos/team/demo/issues/42" => serde_json::json!({
                        "id": 9042,
                        "number": 42,
                        "title": "Render issue markdown",
                        "state": "open",
                        "body": "## Summary\n\n- Check [docs](https://example.test/docs)\n\n```rust\nfn demo() {}\n```",
                        "repository_url": "https://api.github.com/repos/team/demo",
                        "user": {"login": "alice"},
                        "created_at": "2026-10-15T12:00:00Z",
                        "updated_at": "2026-10-15T12:05:00Z",
                        "closed_at": null,
                        "state_reason": null,
                        "milestone": null,
                        "labels": [{"name": "bug", "color": "d73a4a"}],
                        "assignees": [],
                        "comments": 1
                    }),
                    path if path.starts_with("/repos/team/demo/issues/42/comments") => {
                        serde_json::json!([{
                            "id": 5001,
                            "body": "Follow-up note:\n\n```sh\necho ok\n```\n\nSee https://example.test/comment",
                            "user": {"login": "bob"},
                            "created_at": "2026-10-15T12:10:00Z",
                            "updated_at": "2026-10-15T12:10:00Z",
                            "html_url": "https://github.com/team/demo/issues/42#issuecomment-5001"
                        }])
                    }
                    "/repos/team/demo/issues/43" => serde_json::json!({
                        "id": 9043,
                        "number": 43,
                        "title": "Empty body issue",
                        "state": "closed",
                        "body": "",
                        "repository_url": "https://api.github.com/repos/team/demo",
                        "user": {"login": "alice"},
                        "created_at": "2026-10-15T12:00:00Z",
                        "updated_at": "2026-10-15T12:05:00Z",
                        "closed_at": "2026-10-15T13:00:00Z",
                        "state_reason": "completed",
                        "milestone": null,
                        "labels": [],
                        "assignees": [],
                        "comments": 0
                    }),
                    path if path.starts_with("/repos/team/demo/issues/43/comments") => {
                        serde_json::json!([])
                    }
                    "/graphql" => serde_json::json!({
                        "data": {
                            "repository": {
                                "databaseId": 101,
                                "nameWithOwner": "team/demo",
                                "issue": {"databaseId": 9042}
                            }
                        }
                    }),
                    other => panic!("unexpected GitHub request path: {other}"),
                };
                Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body,
                })
            })
        }
    }

    let repo = RepositoryRef::parse("team/demo").unwrap();
    let initial_repo = repo.clone();
    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("sentinel".into()));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.active = true;
                    view.clients = GitHubClients::with_transport(Arc::new(IssueMarkdownFixture));
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Issue(initial_repo, 42), cx);
                    view
                })
            })
        }))
        .unwrap();

    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Both the issue body and the issue comment rendered fenced code blocks
        // through the Markdown renderer with Copy code controls.
        let copy_buttons = window.find_all_by_label("Copy code");
        assert_eq!(
            copy_buttons.len(),
            2,
            "expected Copy code controls for both issue body and issue comment"
        );
        let details = view.read(cx).assistant_context().details;
        assert!(
            details.contains("fn demo() {}"),
            "assistant context must retain the issue body text"
        );
        assert!(
            details.contains("echo ok"),
            "assistant context must retain issue comment text"
        );
    })
    .unwrap();

    // Switching to an issue with an empty body renders no stale Markdown blocks.
    cx.update(|cx| {
        view.update(cx, |this, cx| {
            this.navigate(Route::Issue(repo.clone(), 43), cx);
        });
    });
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.find_all_by_label("Copy code").is_empty(),
            "empty issue body and zero comments must not retain code blocks"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn commit_detail_renders_collapsible_colorized_file_diffs_and_paginates(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::TestWindowExt as _;

    let sha = "a".repeat(40);
    let parent_sha = "b".repeat(40);
    let sha_for_fixture = sha.clone();
    let parent_for_fixture = parent_sha.clone();

    struct CommitDiffFixture {
        sha: String,
        parent_sha: String,
    }
    impl github::Transport for CommitDiffFixture {
        fn request<'a>(
            &'a self,
            _: &'a AccountScope,
            request: github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>>
                    + Send
                    + 'a,
            >,
        > {
            let sha = self.sha.clone();
            let parent_sha = self.parent_sha.clone();
            Box::pin(async move {
                let mut headers = BTreeMap::new();
                let body = if request.path == format!("/repos/team/demo/commits/{sha}")
                    || request.path == format!("/repos/team/demo/commits/{sha}?per_page=1")
                    || request.path == format!("/repos/team/demo/commits/{sha}?per_page=100")
                    || request.path == format!("/repos/team/demo/commits/{sha}?per_page=100&page=1")
                {
                    if request.path.contains("per_page=100") {
                        headers.insert(
                            "link".into(),
                            format!(
                                "<https://api.github.com/repos/team/demo/commits/{sha}?per_page=100&page=2>; rel=\"next\""
                            ),
                        );
                    }
                    serde_json::json!({
                        "sha": sha,
                        "commit": {
                            "message": "Colorize commit diffs\n\nDetailed body",
                            "author": {"name": "Alice", "date": "2026-10-15T12:00:00Z"},
                            "committer": {"date": "2026-10-15T12:00:00Z"}
                        },
                        "author": {"login": "alice"},
                        "html_url": format!("https://github.com/team/demo/commit/{sha}"),
                        "parents": [{"sha": parent_sha}],
                        "stats": {"additions": 4, "deletions": 1, "total": 5},
                        "files": [
                            {
                                "filename": "src/lib.rs",
                                "status": "modified",
                                "additions": 2,
                                "deletions": 1,
                                "changes": 3,
                                "patch": "@@ -1,2 +1,3 @@\n fn main() {}\n-let old = 1;\n+let new = 2;\n+let extra = 3;",
                                "blob_url": format!("https://github.com/team/demo/blob/{sha}/src/lib.rs")
                            },
                            {
                                "filename": "assets/logo.png",
                                "status": "added",
                                "additions": 0,
                                "deletions": 0,
                                "changes": 0,
                                "patch": null,
                                "blob_url": format!("https://github.com/team/demo/blob/{sha}/assets/logo.png")
                            }
                        ]
                    })
                } else if request.path
                    == format!("/repos/team/demo/commits/{sha}?per_page=100&page=2")
                {
                    serde_json::json!({
                        "sha": sha,
                        "files": [{
                            "filename": "src/extra.rs",
                            "status": "added",
                            "additions": 2,
                            "deletions": 0,
                            "changes": 2,
                            "patch": "@@ -0,0 +1,2 @@\n+pub fn extra() {}\n+// done",
                            "blob_url": format!("https://github.com/team/demo/blob/{sha}/src/extra.rs")
                        }]
                    })
                } else if request
                    .path
                    .starts_with(&format!("/repos/team/demo/commits/{parent_sha}"))
                {
                    serde_json::json!({
                        "sha": parent_sha,
                        "commit": {
                            "message": "Parent commit",
                            "author": {"name": "Alice", "date": "2026-10-14T12:00:00Z"},
                            "committer": {"date": "2026-10-14T12:00:00Z"}
                        },
                        "author": {"login": "alice"},
                        "html_url": format!("https://github.com/team/demo/commit/{parent_sha}"),
                        "parents": [],
                        "stats": {"additions": 1, "deletions": 0, "total": 1},
                        "files": [{
                            "filename": "src/lib.rs",
                            "status": "added",
                            "additions": 1,
                            "deletions": 0,
                            "changes": 1,
                            "patch": "@@ -0,0 +1 @@\n+fn main() {}",
                            "blob_url": format!("https://github.com/team/demo/blob/{parent_sha}/src/lib.rs")
                        }]
                    })
                } else {
                    panic!("unexpected GitHub request path: {}", request.path);
                };
                Ok(github::ApiResponse {
                    status: 200,
                    headers,
                    body,
                })
            })
        }
    }

    let repo = RepositoryRef::parse("team/demo").unwrap();
    let initial_repo = repo.clone();
    let initial_sha = sha.clone();
    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.active = true;
                    view.clients = GitHubClients::with_transport(Arc::new(CommitDiffFixture {
                        sha: sha_for_fixture,
                        parent_sha: parent_for_fixture,
                    }));
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Commit(initial_repo, initial_sha), cx);
                    view
                })
            })
        }))
        .unwrap();

    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let pr_files = view
            .read(cx)
            .data
            .as_ref()
            .and_then(|d| d.pr_files.as_ref())
            .expect("commit detail must populate structured diff files");
        assert_eq!(pr_files.len(), 2);
        assert!(view.read(cx).collapsed_files.is_empty());

        // Collapse and re-expand an individual file card.
        window.click("github-file-toggle-0", cx);
        assert!(view.read(cx).collapsed_files.contains("src/lib.rs"));
        assert!(!view.read(cx).collapsed_files.contains("assets/logo.png"));
        window.render_frame(cx);
        window.click("github-file-toggle-0", cx);
        assert!(view.read(cx).collapsed_files.is_empty());

        // Collapse all and expand all controls update all loaded commit files.
        window.render_frame(cx);
        window.click("github-files-collapse-all", cx);
        assert_eq!(view.read(cx).collapsed_files.len(), 2);
        window.render_frame(cx);
        window.click("github-files-expand-all", cx);
        assert!(view.read(cx).collapsed_files.is_empty());

        // Load more appends the second page of commit files.
        window.render_frame(cx);
        window.click("github-load-more", cx);
    })
    .unwrap();

    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let pr_files = view
            .read(cx)
            .data
            .as_ref()
            .and_then(|d| d.pr_files.as_ref())
            .expect("paginated commit files must stay populated");
        assert_eq!(pr_files.len(), 3);
        assert_eq!(pr_files[2].filename, "src/extra.rs");
        // Verify the third file card toggle rendered.
        window.click("github-file-toggle-2", cx);
        assert!(view.read(cx).collapsed_files.contains("src/extra.rs"));
    })
    .unwrap();

    // Navigating to a parent commit resets collapsed_files.
    cx.update(|cx| {
        view.update(cx, |this, cx| {
            this.navigate(Route::Commit(repo.clone(), parent_sha.clone()), cx);
        });
    });
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            view.read(cx).collapsed_files.is_empty(),
            "navigating to a parent commit must clear collapsed_files"
        );
        let pr_files = view
            .read(cx)
            .data
            .as_ref()
            .and_then(|d| d.pr_files.as_ref())
            .expect("parent commit files must populate");
        assert_eq!(pr_files.len(), 1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn organization_member_row_shows_one_profile_button_without_duplicate_author_chip(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::TestWindowExt as _;

    struct MembersFixture;

    impl github::Transport for MembersFixture {
        fn request<'a>(
            &'a self,
            _: &'a AccountScope,
            request: github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                let body = if request.path.starts_with("/orgs/team/members") {
                    serde_json::json!([{
                        "login": "fixture-author",
                        "name": "Demo Contributor",
                        "type": "User",
                        "avatar_url": null,
                        "html_url": "https://github.com/fixture-author"
                    }])
                } else if request.path == "/users/team" || request.path == "/orgs/team" {
                    serde_json::json!({
                        "login": "team",
                        "type": "Organization"
                    })
                } else {
                    serde_json::json!({
                        "login": "fixture-author",
                        "name": "Demo Contributor",
                        "type": "User",
                        "avatar_url": null,
                        "html_url": "https://github.com/fixture-author"
                    })
                };
                Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body,
                })
            })
        }
    }

    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.active = true;
                    view.clients = GitHubClients::with_transport(Arc::new(MembersFixture));
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Members, cx);
                    view
                })
            })
        }))
        .unwrap();

    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("github-item-0").is_some(),
            "member row must expose its primary profile button"
        );
        assert!(
            window.try_find("github-item-author-0").is_none(),
            "member row must not render a duplicate @login author button"
        );
        let row = &view
            .read(cx)
            .data
            .as_ref()
            .expect("members route must populate rows")
            .rows[0];
        assert_eq!(row.title, "fixture-author");
        assert_eq!(
            row.route,
            Some(Route::User("fixture-author".into(), UserTab::Overview))
        );
    })
    .unwrap();
}
