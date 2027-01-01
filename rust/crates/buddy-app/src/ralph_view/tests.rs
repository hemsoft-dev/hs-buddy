use super::form::{
    model_choices, offers_no_pr, offers_skip_review, repository_path, review_model_choices, whole,
};
use super::render::{
    StatTile, advanced_summary, branch, cycle_progress, duration, iteration_progress,
    partition_sidebar_runs, progress, sidebar_run_subtitle, stat_tiles, state_icon, stats,
    time_ago, title,
};
use super::*;
use buddy_core::ralph::launch::{Plan, Script};
use buddy_core::ralph::progress::{Phase, Progress};
use buddy_core::ralph::store::{HostState, Request, RunState, Status};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, VisualTestContext, px};
use std::path::Path;

fn scripts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/ralph-loops")
}

fn catalog() -> Catalog {
    Scripts::at(scripts_dir()).catalog().unwrap()
}

/// Writes a run folder as a host would leave it.
fn write_run(root: &Path, id: &str, created: i64, status: Option<Status>, lines: &str) -> PathBuf {
    let folder = root.join("runs").join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let request = Request {
        id: id.into(),
        created_at: created,
        launch: Launch {
            repository: root.join("my repo"),
            script: Script::Pr,
            pr_number: Some(42),
            model: "sonnet".into(),
            ..Launch::default()
        },
        plan: Plan {
            program: "pwsh".into(),
            git: "git".into(),
            gh: "gh".into(),
            account: None,
            base: None,
            bound: None,
            script: folder.join("ralph-pr.ps1"),
            ralph_script: None,
            arguments: vec![],
            directory: root.to_path_buf(),
            path: Default::default(),
            cycles: 1,
        },
        retry_of: None,
        repository_key: None,
    };
    std::fs::write(
        folder.join("request.json"),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    std::fs::write(folder.join("started"), b"").unwrap();
    if let Some(status) = status {
        std::fs::write(
            folder.join("status.json"),
            serde_json::to_vec(&status).unwrap(),
        )
        .unwrap();
    }
    std::fs::write(folder.join("output.log"), lines).unwrap();
    folder
}

fn status(state: HostState, error: Option<&str>) -> Status {
    Status {
        state,
        host_pid: 1,
        cycle: 1,
        progress: Progress {
            phase: Phase::PrResolving,
            iteration: None,
            stats: buddy_core::ralph::progress::Stats {
                checks: 2,
                total_cost: Some("$0.40".into()),
                total_premium: Some(10),
                ..Default::default()
            },
            branch: Some("feature/x-1a2b3c4d".into()),
            ..Default::default()
        },
        exit_code: (state == HostState::Failed).then_some(3),
        error: error.map(str::to_owned),
        started_at: 1_000,
        updated_at: 1_000,
        finished_at: (state != HostState::Running).then_some(66_000),
    }
}

fn open(
    cx: &mut gpui_kit::TestAppContext,
    width: f32,
    height: f32,
) -> (AnyWindowHandle, Entity<RalphView>) {
    use gpui_kit::{Bounds, Point, WindowBounds, WindowOptions, size};
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::default(),
                        size: size(px(width), px(height)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| RalphView::new(window, cx)),
            )
        }))
        .unwrap()
}

#[test]
fn the_repository_path_is_kept_as_entered() {
    // A folder named with a trailing space is a different folder from the trimmed name.
    assert_eq!(repository_path("/code/repo "), PathBuf::from("/code/repo "));
    assert_eq!(repository_path(" /code/repo"), PathBuf::from(" /code/repo"));
    assert_eq!(repository_path("   "), PathBuf::new());
    assert_eq!(repository_path(""), PathBuf::new());
}

#[test]
fn helpers_describe_runs_in_plain_words() {
    assert_eq!(duration(45_000), "45s");
    assert_eq!(duration(185_000), "3m 05s");
    assert_eq!(duration(7_620_000), "2h 07m");
    assert_eq!(
        stats(&status(HostState::Running, None).progress.stats),
        ["2 checks", "$0.40 (10 premium requests)"]
    );
    assert_eq!(whole(" 7 ", 1..=10, "bad"), Ok(7));
    assert_eq!(whole("0", 1..=10, "bad"), Err("bad".into()));
    assert_eq!(whole("2.5", 1..=10, "bad"), Err("bad".into()));
}

#[test]
fn model_choices_follow_the_provider() {
    let catalog = catalog();
    let copilot = model_choices(&catalog, "copilot");
    assert!(copilot[0].value.is_empty() && copilot[0].title.starts_with("Default ("));
    // The catalog default is a tier; Default names the model it stands for.
    let tier = catalog.model(&catalog.default_model).unwrap();
    assert_eq!(
        copilot[0].title.to_string(),
        format!("Default ({} → {})", catalog.default_model, tier.key)
    );
    assert_eq!(
        model_choices(&catalog, "openrouter")[0].title.to_string(),
        "Default (kimi-k2.6)"
    );
    assert!(
        !copilot
            .iter()
            .any(|choice| choice.value == "deepseek-v4-pro")
    );
    let router = model_choices(&catalog, "openrouter");
    assert!(
        router
            .iter()
            .any(|choice| choice.value == "deepseek-v4-pro")
    );
    let reviews = review_model_choices(&catalog);
    assert!(
        reviews
            .iter()
            .any(|choice| choice.value == "openrouter:deepseek-v4-pro")
    );
    assert!(
        !reviews
            .iter()
            .any(|choice| choice.value == "copilot:deepseek-v4-pro")
    );
}

#[test]
fn run_titles_and_progress_name_the_repository_script_and_state() {
    let root = tempfile::tempdir().unwrap();
    write_run(
        root.path(),
        "a",
        1,
        Some(status(
            HostState::Failed,
            Some("The loop exited with code 3."),
        )),
        "",
    );
    let mut store = Store::at(root.path().to_path_buf()).unwrap();
    let run = store.run("a").unwrap();
    assert_eq!(title(&run, &[]), "my repo · Ralph PR #42");
    assert_eq!(run.state, RunState::Failed);
    assert_eq!(progress(&run), "1m 05s");
}

fn attach(view: &Entity<RalphView>, root: &Path, cx: &mut VisualTestContext) {
    let store = Store::at(root.to_path_buf()).unwrap();
    view.update(cx, |view, cx| view.attach(store, cx));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn refreshes_asked_for_during_a_read_coalesce_into_one(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.refresh(cx);
            assert!(view.refreshing);
            // Ticks while that read is in flight start no read of their own.
            for _ in 0..5 {
                view.refresh(cx);
            }
            assert!(view.refresh_again);
        })
    });
    write_run(
        root.path(),
        "late",
        1,
        Some(status(HostState::Completed, None)),
        "",
    );
    visual.run_until_parked();
    // The queued refresh ran once after the first landed, and nothing is left in flight.
    view.read_with(&visual, |view, _| {
        assert!(!view.refreshing && !view.refresh_again);
        assert_eq!(view.runs.len(), 1);
    });
}

#[gpui_kit::test]
fn a_hidden_section_stops_polling_and_refreshes_when_shown(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|_, cx| view.update(cx, |view, cx| view.set_active(false, cx)));
    write_run(
        root.path(),
        "later",
        1,
        Some(status(HostState::Completed, None)),
        "",
    );
    visual.executor().advance_clock(POLL * 3);
    visual.run_until_parked();
    assert!(view.read_with(&visual, |view, _| view.runs.is_empty()));
    visual.update(|_, cx| view.update(cx, |view, cx| view.set_active(true, cx)));
    visual.run_until_parked();
    assert_eq!(view.read_with(&visual, |view, _| view.runs.len()), 1);
}

#[gpui_kit::test]
fn every_retained_run_is_listed(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    for index in 0..60 {
        write_run(
            root.path(),
            &format!("run-{index:02}"),
            index,
            Some(status(HostState::Completed, None)),
            "",
        );
    }
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    // Recent rows are numbered from 1000; the 60th is there, not cut off at 50.
    assert!(visual.debug_bounds("ralph-run-1059").is_some());
}

#[gpui_kit::test]
fn the_dashboard_lists_active_and_recent_runs(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    // Finished, and running but with no host holding its lock: interrupted.
    write_run(
        root.path(),
        "done",
        2,
        Some(status(HostState::Completed, None)),
        "ok\n",
    );
    write_run(
        root.path(),
        "lost",
        1,
        Some(status(HostState::Running, None)),
        "",
    );
    let live = write_run(
        root.path(),
        "live",
        3,
        Some(status(HostState::Running, None)),
        "",
    );
    let lock = std::fs::File::create(live.join("host.lock")).unwrap();
    lock.lock().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    let states = view.read_with(&visual, |view, _| {
        view.runs
            .iter()
            .map(|run| (run.request.id.clone(), run.state))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        states,
        [
            ("live".to_string(), RunState::Running),
            ("done".to_string(), RunState::Completed),
            ("lost".to_string(), RunState::Interrupted),
        ]
    );
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("ralph-active").is_some());
    assert!(visual.debug_bounds("ralph-recent").is_some());
    assert!(visual.debug_bounds("ralph-scripts").is_some());
    drop(lock);
}

#[gpui_kit::test]
fn the_launch_form_keeps_launch_visible_and_reports_input_errors(
    cx: &mut gpui_kit::TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 900., 650.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            assert!(
                view.catalog.is_some(),
                "the bundled scripts load: {:?}",
                view.error
            );
            view.new_form(Script::Pr, None, window, cx);
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let actions = visual.debug_bounds("ralph-form-actions").unwrap();
    assert!(
        actions.bottom() <= px(650.),
        "Launch must be visible: {actions:?}"
    );
    // No pull request number: refused before anything is recorded.
    visual.update(|_, cx| view.update(cx, |view, cx| view.launch(cx)));
    visual.run_until_parked();
    let error = view.read_with(&visual, |view, _| view.error.clone());
    assert_eq!(
        error.as_deref(),
        Some("Enter the pull request number for Ralph PR.")
    );
    assert!(
        std::fs::read_dir(root.path().join("runs"))
            .unwrap()
            .next()
            .is_none()
    );
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            let form = view.form.as_ref().unwrap();
            form.fields["pr"].update(cx, |input, cx| input.set_value("12", window, cx));
            let launch = form.launch(cx).unwrap();
            assert_eq!(launch.pr_number, Some(12));
            assert_eq!(launch.script, Script::Pr);
            assert!(!launch.merge);
        })
    });
    // Validation runs in the core: a missing repository is refused there.
    visual.update(|_, cx| view.update(cx, |view, cx| view.launch(cx)));
    visual.run_until_parked();
    let error = view.read_with(&visual, |view, _| view.error.clone());
    assert_eq!(error.as_deref(), Some("Choose a repository folder."));
}

#[gpui_kit::test]
fn advanced_options_open_on_demand_and_reach_the_launch(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.new_form(Script::Ralph, None, window, cx)
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("ralph-advanced").is_some());
    let launch = visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            let form = view.form.as_mut().unwrap();
            // Closed and off by default: a loop runs silent, as before.
            assert!(!form.advanced);
            let launch = form.launch(cx).unwrap();
            assert!(launch.work_until.is_empty());
            assert!(!launch.skip_review && !launch.no_pr && !launch.announce);
            form.advanced = true;
            form.fields["work_until"]
                .update(cx, |input, cx| input.set_value(" 08:00 ", window, cx));
            form.skip_review = true;
            form.no_pr = true;
            form.announce = true;
            form.launch(cx).unwrap()
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(launch.work_until, "08:00");
    assert!(launch.skip_review && launch.no_pr && launch.announce);
    // A retried run reopens its options; Ralph Issues drops the two it has no use for.
    let retried = visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.new_form(Script::Issues, Some(&launch), window, cx);
            let form = view.form.as_ref().unwrap();
            assert!(form.advanced);
            assert!(!form.offers_skip_review() && !form.offers_no_pr());
            form.launch(cx).unwrap()
        })
    });
    assert_eq!(retried.work_until, "08:00");
    assert!(!retried.skip_review && !retried.no_pr && retried.announce);
}

#[test]
fn the_detail_names_the_advanced_options_a_run_used() {
    let mut launch = Launch::default();
    assert_eq!(advanced_summary(&launch), None);
    launch.work_until = "08:00".into();
    launch.no_pr = true;
    assert_eq!(
        advanced_summary(&launch).as_deref(),
        Some("Options: work until 08:00 · no pull request")
    );
    launch.skip_review = true;
    launch.announce = true;
    assert_eq!(
        advanced_summary(&launch).as_deref(),
        Some("Options: work until 08:00 · skip review · no pull request · announce")
    );
}

#[gpui_kit::test]
fn provider_model_and_agent_share_one_row_at_the_windows_runner_width(
    cx: &mut gpui_kit::TestAppContext,
) {
    // The installed Windows run is 1044 px wide, which leaves the Ralph view about 980 px
    // next to the sidebar. A wrapped row pushed the merge option below the fold there.
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 980., 650.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.new_form(Script::Ralph, None, window, cx)
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let provider = visual.debug_bounds("ralph-provider").unwrap();
    let agent = visual.debug_bounds("ralph-agent").unwrap();
    assert!(
        agent.top() == provider.top(),
        "work agent wrapped: provider {provider:?}, agent {agent:?}"
    );
}

/// The prompt shows at least five lines, as Electron's rows=5 textarea, so
/// a handed-off issue's title and body are on screen before Launch (the
/// installed Windows scene of #1037 showed only the title line).
#[gpui_kit::test]
fn the_prompt_shows_an_issue_handoffs_body_before_launch(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.open_handoff(
                Handoff::issue(
                    GitHubBinding::new(101, "fixture-org/native-demo").unwrap(),
                    11,
                    "Synthetic issue",
                    "Synthetic issue body",
                    None,
                    None,
                ),
                window,
                cx,
            )
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let prompt = visual.debug_bounds("ralph-prompt").unwrap();
    let provider = visual.debug_bounds("ralph-provider").unwrap();
    // The provider select is one control line under its label; the prompt's
    // five lines are far taller than that whole block.
    assert!(
        prompt.size.height > provider.size.height * 1.5,
        "prompt shows fewer than five lines"
    );
    visual.update(|_, cx| {
        let form = view.read(cx).form.as_ref().unwrap();
        let text = form.prompt.read(cx).value().to_string();
        assert_eq!(text.lines().count(), 5, "title, body and instruction lines");
    });
}

#[gpui_kit::test]
fn the_detail_page_shows_logs_errors_and_confirms_stop(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    write_run(
        root.path(),
        "failed",
        1,
        Some(status(
            HostState::Failed,
            Some("The loop exited with code 3."),
        )),
        "== Check 1\n[stderr] boom\n",
    );
    let live = write_run(
        root.path(),
        "live",
        2,
        Some(status(HostState::Running, None)),
        "working\n",
    );
    let lock = std::fs::File::create(live.join("host.lock")).unwrap();
    lock.lock().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|_, cx| view.update(cx, |view, cx| view.open_detail("failed".into(), cx)));
    visual.run_until_parked();
    let lines = view.read_with(&visual, |view, _| view.output.0.clone());
    assert_eq!(lines, ["== Check 1", "[stderr] boom"]);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("ralph-run-error").is_some());
    assert!(visual.debug_bounds("ralph-log").is_some());
    visual.update(|_, cx| view.update(cx, |view, cx| view.open_detail("live".into(), cx)));
    visual.run_until_parked();
    // The first press only asks; the request is written after confirmation.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.stop_confirm = Some("live".into());
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(!live.join("stop").exists());
    // Stop must remain responsive even while a launch or retry preparation is in flight (`busy = true`).
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.busy = true;
            view.stop("live".into(), cx);
        })
    });
    visual.run_until_parked();
    assert!(live.join("stop").exists());
    visual.update(|_, cx| view.update(cx, |view, _| view.busy = false));
    let state = view.read_with(&visual, |view, _| view.run("live").map(|run| run.state));
    assert_eq!(state, Some(RunState::Stopping));
    drop(lock);
}

#[test]
fn github_handoffs_match_electrons_prefill() {
    let binding = GitHubBinding::new(101, "hemsoft/hs-buddy").unwrap();
    let issue = Handoff::issue(
        binding.clone(),
        12,
        "Crash on save",
        "",
        Some(PathBuf::from("repo")),
        Some("HemSoft".into()),
    );
    assert_eq!(issue.binding, binding);
    assert_eq!(issue.account.as_deref(), Some("HemSoft"));
    assert_eq!(issue.script, Script::Ralph);
    assert_eq!(issue.branch, "fix/issue-12");
    assert_eq!(
        issue.prompt,
        "Fix GitHub Issue #12: Crash on save\n\n(no description provided)\n\nImplement the fix, run tests, and commit your changes."
    );
    let pull = Handoff::pull_request(binding.clone(), 7, None, None);
    assert_eq!(pull.binding, binding);
    assert_eq!((pull.script, pull.pr_number), (Script::Pr, Some(7)));
    let user = |username: &str, org: &str, root: Option<&str>| buddy_core::config::GitHubAccount {
        username: username.into(),
        org: org.into(),
        repo_root: root.map(str::to_owned),
        usage_provider: None,
        extra: Default::default(),
    };
    let account = |org: &str, root: Option<&str>| user("me", org, root);
    let accounts = [
        account("other", Some("/x")),
        account("HemSoft", Some("/code/hemsoft")),
    ];
    let empty_home = tempfile::tempdir().unwrap();
    assert_eq!(
        local_repository_with_home(
            &accounts,
            "hemsoft",
            "hs-buddy",
            None,
            Some(empty_home.path())
        ),
        Some(PathBuf::from("/code/hemsoft").join("hs-buddy"))
    );
    assert_eq!(
        local_repository_with_home(
            &[account("HemSoft", None)],
            "HemSoft",
            "x",
            None,
            Some(empty_home.path())
        ),
        None
    );
    assert_eq!(
        local_repository_with_home(&accounts, "unknown", "x", None, Some(empty_home.path())),
        None
    );
    // Two accounts in one organization: the selected account's root wins.
    let shared = [
        user("first", "team", Some("/first")),
        user("second", "team", Some("/second")),
    ];
    assert_eq!(
        local_repository_with_home(
            &shared,
            "team",
            "app",
            Some("Second"),
            Some(empty_home.path())
        ),
        Some(PathBuf::from("/second").join("app"))
    );
    assert_eq!(
        local_repository_with_home(&shared, "team", "app", None, Some(empty_home.path())),
        Some(PathBuf::from("/first").join("app"))
    );
    // The selected account has no root: never another account's clone.
    let partial = [
        user("first", "team", Some("/first")),
        user("second", "team", None),
    ];
    assert_eq!(
        local_repository_with_home(
            &partial,
            "team",
            "app",
            Some("second"),
            Some(empty_home.path())
        ),
        None
    );
    // Standard clone discovery under ~/github/<owner>/<name> still works when present.
    let discovered = empty_home.path().join("github/team/discovered");
    std::fs::create_dir_all(&discovered).unwrap();
    assert_eq!(
        local_repository_with_home(
            &partial,
            "team",
            "discovered",
            Some("second"),
            Some(empty_home.path())
        ),
        Some(discovered)
    );
}

#[gpui_kit::test]
fn a_handoff_opens_a_filled_form_without_starting_anything(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    let repository = root.path().join("clone");
    let binding = GitHubBinding::new(101, "hemsoft/hs-buddy").unwrap();
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.open_handoff(
                Handoff::pull_request(
                    binding.clone(),
                    7,
                    Some(repository.clone()),
                    Some("HemSoft".into()),
                ),
                window,
                cx,
            );
            assert_eq!(view.page, Page::Launch);
            let launch = view.form.as_ref().unwrap().launch(cx).unwrap();
            assert_eq!(launch.script, Script::Pr);
            assert_eq!(launch.pr_number, Some(7));
            assert_eq!(launch.repository, repository);
            assert_eq!(launch.github_binding, Some(binding.clone()));
            // Editing the repository path to another folder (e.g. a fork) preserves the binding.
            let fork = root.path().join("fork-clone");
            view.form.as_ref().unwrap().fields["repository"].update(cx, |input, cx| {
                input.set_value(fork.display().to_string(), window, cx)
            });
            let edited = view.form.as_ref().unwrap().launch(cx).unwrap();
            assert_eq!(edited.repository, fork);
            assert_eq!(edited.github_binding, Some(binding.clone()));
            // The loop works as the account the GitHub view showed.
            assert_eq!(launch.account.as_deref(), Some("HemSoft"));
        })
    });
    assert!(
        std::fs::read_dir(root.path().join("runs"))
            .unwrap()
            .next()
            .is_none()
    );
}

/// Without the issue's local clone the form's repository stays empty, never
/// the last run's checkout of another repository (review of #1037).
#[gpui_kit::test]
fn a_handoff_without_a_local_clone_never_offers_the_last_runs_checkout(
    cx: &mut gpui_kit::TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    write_run(
        root.path(),
        "earlier",
        1,
        Some(status(HostState::Completed, None)),
        "log\n",
    );
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            assert!(!view.last_repository().is_empty());
            let binding = GitHubBinding::new(101, "fixture-org/native-demo").unwrap();
            for handoff in [
                Handoff::issue(binding.clone(), 11, "Synthetic issue", "", None, None),
                Handoff::pull_request(binding.clone(), 7, None, None),
            ] {
                view.open_handoff(handoff, window, cx);
                assert_eq!(view.page, Page::Launch);
                let launch = view.form.as_ref().unwrap().launch(cx).unwrap();
                assert!(launch.repository.as_os_str().is_empty());
                assert_eq!(launch.github_binding, Some(binding.clone()));
            }
        })
    });
}

#[gpui_kit::test]
fn a_late_log_for_another_run_never_replaces_the_open_runs_log(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    write_run(
        root.path(),
        "a",
        1,
        Some(status(HostState::Completed, None)),
        "log of a\n",
    );
    write_run(
        root.path(),
        "b",
        2,
        Some(status(HostState::Completed, None)),
        "log of b\n",
    );
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|_, cx| view.update(cx, |view, cx| view.open_detail("b".into(), cx)));
    visual.run_until_parked();
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            let runs = view.runs.clone();
            // A refresh started while run a was open completes after b was opened.
            view.apply(
                runs,
                Some(("a".into(), (vec!["log of a".into()], false))),
                cx,
            );
            assert_eq!(view.output.0, ["log of b"]);
        })
    });
}

#[test]
fn the_branch_shown_is_the_one_the_loop_created() {
    let root = tempfile::tempdir().unwrap();
    write_run(
        root.path(),
        "printed",
        1,
        Some(status(HostState::Running, None)),
        "",
    );
    write_run(root.path(), "pending", 2, None, "");
    let mut store = Store::at(root.path().to_path_buf()).unwrap();
    assert_eq!(branch(&store.run("printed").unwrap()), "feature/x-1a2b3c4d");
    let mut pending = store.run("pending").unwrap();
    pending.request.launch.script = Script::Ralph;
    assert_eq!(branch(&pending), "created by the loop");
    pending.request.launch.branch = "fix/issue-12".into();
    assert_eq!(
        branch(&pending),
        "fix/issue-12-… (suffix added by the loop)"
    );
    // Neither Ralph Issues nor Ralph PR creates a branch.
    pending.request.launch.script = Script::Issues;
    assert_eq!(branch(&pending), "current checkout");
    pending.request.launch.script = Script::Pr;
    assert_eq!(branch(&pending), "the pull request's branch");
}

#[gpui_kit::test]
fn a_github_handoff_waits_for_the_scripts_to_load(cx: &mut gpui_kit::TestAppContext) {
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            assert!(view.catalog.is_none());
            let binding = GitHubBinding::new(101, "fixture-org/native-demo").unwrap();
            view.open_handoff(
                Handoff::pull_request(binding.clone(), 7, None, None),
                window,
                cx,
            );
            assert_eq!(view.page, Page::Dashboard);
            assert!(view.pending_handoff.is_some());
            view.catalog = Some(catalog());
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            assert_eq!(view.page, Page::Launch);
            assert!(view.pending_handoff.is_none());
            let launch = view.form.as_ref().unwrap().launch(cx).unwrap();
            assert_eq!(launch.pr_number, Some(7));
            assert_eq!(
                launch.github_binding,
                Some(GitHubBinding::new(101, "fixture-org/native-demo").unwrap())
            );
        })
    });
}

#[gpui_kit::test]
fn a_failed_script_load_stays_visible_through_a_handoff(cx: &mut gpui_kit::TestAppContext) {
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.catalog_error =
                Some("The bundled Ralph scripts could not be prepared: denied".into());
            view.error = None;
            view.open_handoff(
                Handoff::pull_request(
                    GitHubBinding::new(101, "fixture-org/native-demo").unwrap(),
                    7,
                    None,
                    None,
                ),
                window,
                cx,
            );
            assert!(view.pending_handoff.is_none());
            assert_eq!(
                view.error.as_deref(),
                Some("The bundled Ralph scripts could not be prepared: denied")
            );
            view.new_form(Script::Ralph, None, window, cx);
            assert_eq!(
                view.error.as_deref(),
                Some("The bundled Ralph scripts could not be prepared: denied")
            );
        })
    });
}

#[gpui_kit::test]
fn a_start_or_stop_notice_goes_once_its_run_settles(cx: &mut gpui_kit::TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let live = write_run(
        root.path(),
        "live",
        1,
        Some(status(HostState::Running, None)),
        "",
    );
    let lock = std::fs::File::create(live.join("host.lock")).unwrap();
    lock.lock().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|_, cx| {
        view.update(cx, |view, _| {
            view.notice = Some("Stop requested. The loop's own processes are being ended.".into());
            view.notice_run = Some("live".into());
        })
    });
    visual.update(|_, cx| view.update(cx, |view, cx| view.refresh(cx)));
    visual.run_until_parked();
    assert!(view.read_with(&visual, |view, _| view.notice.is_some()));
    std::fs::write(
        live.join("status.json"),
        serde_json::to_vec(&status(HostState::Stopped, None)).unwrap(),
    )
    .unwrap();
    drop(lock);
    visual.update(|_, cx| view.update(cx, |view, cx| view.refresh(cx)));
    visual.run_until_parked();
    assert!(view.read_with(&visual, |view, _| view.notice.is_none()
        && view.notice_run.is_none()));
}

/// The form offers Skip review and No pull request exactly for the bundled scripts whose
/// `param(...)` block declares them, so no checkbox leads to a launch that is refused.
#[test]
fn advanced_options_are_offered_only_where_the_script_declares_them() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/ralph-loops");
    let mut scripts = vec![Script::Ralph, Script::Pr, Script::Issues];
    let mut templates: Vec<_> = std::fs::read_dir(root.join("scripts"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".ps1"))
        .collect();
    templates.sort();
    assert!(templates.len() >= 6, "bundled templates: {templates:?}");
    scripts.extend(templates.into_iter().map(Script::Template));
    for script in scripts {
        let text = std::fs::read_to_string(root.join(script.relative_path())).unwrap();
        let declared = buddy_core::ralph::scripts::declared_parameters(&text);
        assert_eq!(
            offers_skip_review(&script),
            declared.contains("SkipReview"),
            "Skip review for {script:?}"
        );
        assert_eq!(
            offers_no_pr(&script),
            declared.contains("NoPR"),
            "No pull request for {script:?}"
        );
    }
}

#[gpui_kit::test]
fn clicking_selected_sidebar_script_preserves_unsaved_launch_draft(
    cx: &mut gpui_kit::TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.new_form(Script::Ralph, None, window, cx);
            view.form.as_ref().unwrap().fields["repository"].update(cx, |input, cx| {
                input.set_value("/unsaved/draft/repo", window, cx)
            });
        })
    });
    let draft_before = view.read_with(&visual, |view, cx| {
        view.form.as_ref().unwrap().fields["repository"]
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(draft_before, "/unsaved/draft/repo");
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.select_sidebar_script(Script::Ralph, window, cx);
        })
    });
    let draft_after = view.read_with(&visual, |view, cx| {
        view.form.as_ref().unwrap().fields["repository"]
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(draft_after, "/unsaved/draft/repo");
    // Switching to another script opens its form while preserving the first script's draft.
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.select_sidebar_script(Script::Pr, window, cx);
            view.form.as_ref().unwrap().fields["repository"].update(cx, |input, cx| {
                input.set_value("/pr/draft/repo", window, cx)
            });
        })
    });
    assert_eq!(
        view.read_with(&visual, |view, _| view
            .form
            .as_ref()
            .map(|form| form.script.clone())),
        Some(Script::Pr)
    );
    // Returning to Ralph restores the original unsaved draft instead of resetting it.
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.select_sidebar_script(Script::Ralph, window, cx);
        })
    });
    let restored_ralph = view.read_with(&visual, |view, cx| {
        view.form.as_ref().unwrap().fields["repository"]
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(restored_ralph, "/unsaved/draft/repo");
    // Returning to Pr restores its unsaved draft as well.
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.select_sidebar_script(Script::Pr, window, cx);
        })
    });
    let restored_pr = view.read_with(&visual, |view, cx| {
        view.form.as_ref().unwrap().fields["repository"]
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(restored_pr, "/pr/draft/repo");
    // Returning from a run detail view back to the same script also preserves the draft.
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.open_detail("existing-run".into(), cx);
            assert_eq!(view.page, Page::Detail("existing-run".into()));
            view.select_sidebar_script(Script::Pr, window, cx);
            assert_eq!(view.page, Page::Launch);
        })
    });
    let restored_after_detail = view.read_with(&visual, |view, cx| {
        view.form.as_ref().unwrap().fields["repository"]
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(restored_after_detail, "/pr/draft/repo");
    // Navigating to Dashboard and then opening a different script keeps both drafts
    // and produces distinct tab destinations per script.
    let pr_key = view.read_with(&visual, |view_state, cx| {
        view_state.destination(view.clone(), cx).key
    });
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.open_dashboard(cx);
            assert_eq!(view.page, Page::Dashboard);
            view.select_sidebar_script(Script::Issues, window, cx);
            assert_eq!(view.page, Page::Launch);
        })
    });
    let issues_key = view.read_with(&visual, |view_state, cx| {
        view_state.destination(view.clone(), cx).key
    });
    assert_ne!(pr_key, issues_key);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.select_sidebar_script(Script::Pr, window, cx);
            assert_eq!(view.page, Page::Launch);
        })
    });
    let restored_after_dashboard = view.read_with(&visual, |view, cx| {
        view.form.as_ref().unwrap().fields["repository"]
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(restored_after_dashboard, "/pr/draft/repo");
    // Restoring a Dashboard tab destination also preserves the active draft.
    let dashboard_destination = view.update(&mut visual, |view_state, cx| {
        view_state.open_dashboard(cx);
        view_state.destination(view.clone(), cx)
    });
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.select_sidebar_script(Script::Ralph, window, cx);
        });
        (dashboard_destination.restore)(window, cx);
        view.update(cx, |view, cx| {
            assert_eq!(view.page, Page::Dashboard);
            view.select_sidebar_script(Script::Ralph, window, cx);
        });
    });
    let restored_after_tab = view.read_with(&visual, |view, cx| {
        view.form.as_ref().unwrap().fields["repository"]
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(restored_after_tab, "/unsaved/draft/repo");
    // Starting script A and switching to script B's tab before A completes clears
    // only script A's draft while preserving script B's draft.
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.executable = Some(root.path().join("buddy"));
            view.operate_unlocked(
                |_, _| Ok(Some("launched-ralph".into())),
                "Loop started.",
                None,
                Some(Script::Ralph),
                cx,
            );
            view.select_sidebar_script(Script::Pr, window, cx);
        });
    });
    visual.run_until_parked();
    view.read_with(&visual, |view, _| {
        assert_eq!(view.page, Page::Detail("launched-ralph".into()));
        assert!(
            !view
                .drafts
                .iter()
                .any(|draft| draft.script == Script::Ralph)
        );
        assert!(view.drafts.iter().any(|draft| draft.script == Script::Pr));
    });
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.select_sidebar_script(Script::Pr, window, cx);
        });
    });
    let preserved_pr = view.read_with(&visual, |view, cx| {
        view.form.as_ref().unwrap().fields["repository"]
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(preserved_pr, "/pr/draft/repo");
}

#[gpui_kit::test]
fn ralph_pr_auto_approve_defaults_on_for_fresh_and_handoff_and_preserves_retry(
    cx: &mut gpui_kit::TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);

    let repository = root.path().join("clone");
    let binding = GitHubBinding::new(101, "hemsoft-dev/hs-buddy").unwrap();

    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            // 1. Fresh Ralph PR form defaults auto_approve to true and emits -AutoApprove.
            view.new_form(Script::Pr, None, window, cx);
            let form = view.form.as_ref().unwrap();
            assert!(form.auto_approve);
            form.fields["pr"].update(cx, |input, cx| input.set_value("42", window, cx));
            let launch = form.launch(cx).unwrap();
            assert!(launch.auto_approve);
            let declared = std::collections::BTreeSet::from([
                "Autopilot".to_string(),
                "PRNumber".to_string(),
                "NoAudio".to_string(),
                "AutoApprove".to_string(),
                "RequireMerge".to_string(),
            ]);
            let args = launch.arguments(&declared, None);
            assert!(args.iter().any(|arg| arg == "-AutoApprove"));
            assert!(!args.iter().any(|arg| arg == "-RequireMerge"));

            // 2. Fresh GitHub PR handoff also defaults auto_approve to true.
            view.open_handoff(
                Handoff::pull_request(
                    binding.clone(),
                    42,
                    Some(repository.clone()),
                    Some("HemSoft".into()),
                ),
                window,
                cx,
            );
            let handoff_form = view.form.as_ref().unwrap();
            assert!(handoff_form.auto_approve);
            assert!(handoff_form.launch(cx).unwrap().auto_approve);

            // 3. Retrying a prior Ralph PR run preserves auto_approve = false.
            let prior_off = Launch {
                script: Script::Pr,
                pr_number: Some(42),
                auto_approve: false,
                ..Launch::default()
            };
            view.new_form(Script::Pr, Some(&prior_off), window, cx);
            let retry_off_form = view.form.as_ref().unwrap();
            assert!(!retry_off_form.auto_approve);
            assert!(!retry_off_form.launch(cx).unwrap().auto_approve);

            // 4. Retrying a prior Ralph PR run preserves auto_approve = true.
            let prior_on = Launch {
                script: Script::Pr,
                pr_number: Some(42),
                auto_approve: true,
                ..Launch::default()
            };
            view.new_form(Script::Pr, Some(&prior_on), window, cx);
            let retry_on_form = view.form.as_ref().unwrap();
            assert!(retry_on_form.auto_approve);
            assert!(retry_on_form.launch(cx).unwrap().auto_approve);

            // 5. Non-PR scripts keep auto_approve false even if previous had it true.
            for script in [Script::Ralph, Script::Issues] {
                view.new_form(script.clone(), None, window, cx);
                let fresh = view.form.as_ref().unwrap();
                assert!(!fresh.auto_approve);
                assert!(!fresh.launch(cx).unwrap().auto_approve);

                let stale_on = Launch {
                    script: script.clone(),
                    auto_approve: true,
                    ..Launch::default()
                };
                view.new_form(script, Some(&stale_on), window, cx);
                let retried = view.form.as_ref().unwrap();
                assert!(!retried.auto_approve);
                assert!(!retried.launch(cx).unwrap().auto_approve);
            }
        });
    });
}

#[test]
fn sidebar_partition_icons_subtitles_progress_and_stat_tiles_match_parity() {
    use buddy_core::ralph::progress::Stats;
    use gpui_kit::assets::IconName;

    assert_eq!(state_icon(RunState::Starting), IconName::Clock);
    assert_eq!(state_icon(RunState::Running), IconName::LoaderCircle);
    assert_eq!(state_icon(RunState::Stopping), IconName::LoaderCircle);
    assert_eq!(state_icon(RunState::Completed), IconName::CircleCheck);
    assert_eq!(state_icon(RunState::Failed), IconName::CircleX);
    assert_eq!(state_icon(RunState::Stopped), IconName::TriangleAlert);
    assert_eq!(state_icon(RunState::Interrupted), IconName::TriangleAlert);

    let now = 10_000_000;
    assert_eq!(time_ago(now - 30_000, now), "just now");
    assert_eq!(time_ago(now - 5 * 60_000, now), "5m ago");
    assert_eq!(time_ago(now - 3 * 3_600_000, now), "3h ago");
    assert_eq!(time_ago(now - 2 * 86_400_000, now), "2d ago");

    let all_stats = Stats {
        scan_iterations: 4,
        issues_created: 3,
        checks: 7,
        agent_turns: 5,
        reviews: 2,
        copilot_prs: 1,
        total_cost: Some("$1.44".into()),
        total_premium: Some(36),
    };
    assert_eq!(
        stat_tiles(&all_stats),
        vec![
            StatTile {
                value: "4".into(),
                label: "Scans".into(),
                wide: false
            },
            StatTile {
                value: "3".into(),
                label: "Issues Created".into(),
                wide: false
            },
            StatTile {
                value: "7".into(),
                label: "Checks".into(),
                wide: false
            },
            StatTile {
                value: "5".into(),
                label: "Agent Turns".into(),
                wide: false
            },
            StatTile {
                value: "2".into(),
                label: "Reviews".into(),
                wide: false
            },
            StatTile {
                value: "1".into(),
                label: "Copilot PRs".into(),
                wide: false
            },
            StatTile {
                value: "$1.44".into(),
                label: "36 premium".into(),
                wide: true
            },
        ]
    );
    assert!(stat_tiles(&Stats::default()).is_empty());

    // Active and recent runs partition cleanly and cap recent sidebar runs at 10.
    let root = tempfile::tempdir().unwrap();
    let mut active_status = status(HostState::Running, None);
    active_status.progress.phase = Phase::Iterating;
    active_status.progress.iteration = Some(2);
    write_run(
        root.path(),
        "run-active",
        now - 120_000,
        Some(active_status),
        "",
    );
    // Override active run's request to Script::Ralph with 5 iterations and 3 cycles.
    let active_req_path = root.path().join("runs/run-active/request.json");
    let mut req: Request =
        serde_json::from_slice(&std::fs::read(&active_req_path).unwrap()).unwrap();
    req.launch.script = Script::Ralph;
    req.launch.iterations = 5;
    req.launch.cycles = 3;
    req.plan.cycles = 3;
    std::fs::write(&active_req_path, serde_json::to_vec(&req).unwrap()).unwrap();

    for i in 0..12 {
        let mut done = status(HostState::Completed, None);
        done.finished_at = Some(now - (i + 1) * 60_000);
        write_run(
            root.path(),
            &format!("run-done-{i:02}"),
            now - (i + 2) * 60_000,
            Some(done),
            "",
        );
    }

    let mut store = Store::at(root.path().to_path_buf()).unwrap();
    let all = store.runs();
    let (active, recent) = partition_sidebar_runs(&all);
    // Without a live host lock, store marks an unowned running status as Interrupted;
    // exercise active subtitle & progress directly by setting state to Running.
    assert_eq!(active.len(), 0);
    assert_eq!(recent.len(), 10);

    let mut active_run = all
        .iter()
        .find(|r| r.request.id == "run-active")
        .unwrap()
        .clone();
    active_run.state = RunState::Running;
    assert_eq!(sidebar_run_subtitle(&active_run, now), "2/5");
    assert_eq!(iteration_progress(&active_run), Some((2, 5, 40)));
    assert_eq!(cycle_progress(&active_run), Some((1, 3, 33)));

    let done_run = all.iter().find(|r| r.request.id == "run-done-04").unwrap();
    assert_eq!(sidebar_run_subtitle(done_run, now), "5m ago");
}

#[gpui_kit::test]
fn template_launch_form_enables_repeat_cycles_and_renders_progress_and_stats(
    cx: &mut gpui_kit::TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let now = buddy_core::ralph::store::now_ms();

    let mut active_status = status(HostState::Running, None);
    active_status.progress.phase = Phase::Iterating;
    active_status.progress.iteration = Some(3);
    active_status.progress.stats = buddy_core::ralph::progress::Stats {
        scan_iterations: 2,
        issues_created: 1,
        checks: 4,
        agent_turns: 3,
        reviews: 2,
        copilot_prs: 1,
        total_cost: Some("$0.92".into()),
        total_premium: Some(23),
    };
    write_run(
        root.path(),
        "active-loop",
        now - 90_000,
        Some(active_status),
        "== Iteration 3/5\n",
    );
    let req_path = root.path().join("runs/active-loop/request.json");
    let mut req: Request = serde_json::from_slice(&std::fs::read(&req_path).unwrap()).unwrap();
    req.launch.script = Script::Template("ralph-simplisticate.ps1".into());
    req.launch.iterations = 5;
    req.launch.cycles = 3;
    req.plan.cycles = 3;
    std::fs::write(&req_path, serde_json::to_vec(&req).unwrap()).unwrap();

    let mut done_status = status(HostState::Completed, None);
    done_status.finished_at = Some(now - 180_000);
    write_run(
        root.path(),
        "recent-loop",
        now - 300_000,
        Some(done_status),
        "done\n",
    );

    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);

    // 1. Template form accepts repeat cycles 1..50 and merge flag.
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.new_form(
                Script::Template("ralph-simplisticate.ps1".into()),
                None,
                window,
                cx,
            );
            let form = view.form.as_mut().unwrap();
            form.merge = true;
            form.fields["cycles"].update(cx, |input, cx| input.set_value("4", window, cx));
            let launch = form.launch(cx).unwrap();
            assert_eq!(launch.cycles, 4);
            assert!(launch.merge);
        });
    });

    // 2. Dashboard active card shows a progress bar and detail view shows progress bar + 7-tile stats grid.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.open_dashboard(cx);
            if let Some(run) = view.runs.iter_mut().find(|r| r.request.id == "active-loop") {
                run.state = RunState::Running;
            }
            cx.notify();
        });
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("ralph-card-progress-0").is_some());

    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.open_detail("active-loop".into(), cx);
            if let Some(run) = view.runs.iter_mut().find(|r| r.request.id == "active-loop") {
                run.state = RunState::Running;
            }
            cx.notify();
        });
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("ralph-progress-card").is_some());
    assert!(visual.debug_bounds("ralph-detail-progress").is_some());
    assert!(visual.debug_bounds("ralph-detail-cycle-progress").is_some());
    assert!(visual.debug_bounds("ralph-stats-grid").is_some());
    for selector in [
        "ralph-stat-tile-0",
        "ralph-stat-tile-1",
        "ralph-stat-tile-2",
        "ralph-stat-tile-3",
        "ralph-stat-tile-4",
        "ralph-stat-tile-5",
        "ralph-stat-tile-6",
    ] {
        assert!(
            visual.debug_bounds(selector).is_some(),
            "missing stat tile {selector}"
        );
    }
}

#[gpui_kit::test]
fn template_form_refreshes_override_prompt_when_repository_changes(
    cx: &mut gpui_kit::TestAppContext,
) {
    let root = tempfile::tempdir().unwrap();
    let repo_a = root.path().join("repo-a");
    let repo_b = root.path().join("repo-b");
    std::fs::create_dir_all(repo_a.join(".git")).unwrap();
    std::fs::create_dir_all(repo_a.join("scripts")).unwrap();
    std::fs::create_dir_all(repo_b.join(".git")).unwrap();
    std::fs::write(
        repo_a.join("scripts/ralph-simplisticate.ps1"),
        "# ralph-simplisticate.ps1 — Repo A override.\nparam([int]$Max)\n$customPrompt = @'\nRepo A custom prompt\n'@\n",
    )
    .unwrap();

    let (window, view) = open(cx, 1200., 820.);
    let mut visual = VisualTestContext::from_window(window, cx);
    attach(&view, root.path(), &mut visual);

    let (repo_field, prompt_field) = visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.new_form(
                Script::Template("ralph-simplisticate.ps1".into()),
                None,
                window,
                cx,
            );
            let form = view.form.as_ref().unwrap();
            let bundled_prompt = form.prompt.read(cx).value().to_string();
            assert!(!bundled_prompt.is_empty());
            // Unedited template form emits an empty prompt so overrides use their own prompt.
            assert!(form.launch(cx).unwrap().prompt.is_empty());
            (form.fields["repository"].clone(), form.prompt.clone())
        })
    });
    // Switching repository to Repo A refreshes the visible prompt to Repo A's override.
    visual.update(|window, cx| {
        repo_field.update(cx, |input, cx| {
            input.set_value(repo_a.display().to_string(), window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let form = view.read(cx).form.as_ref().unwrap();
        assert_eq!(
            form.prompt.read(cx).value().as_str(),
            "Repo A custom prompt"
        );
        assert!(form.launch(cx).unwrap().prompt.is_empty());
    });
    // Switching to Repo B (no override) restores the bundled prompt instead of leaking Repo A's prompt.
    visual.update(|window, cx| {
        repo_field.update(cx, |input, cx| {
            input.set_value(repo_b.display().to_string(), window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let form = view.read(cx).form.as_ref().unwrap();
        assert_ne!(
            form.prompt.read(cx).value().as_str(),
            "Repo A custom prompt"
        );
        assert!(form.launch(cx).unwrap().prompt.is_empty());
    });
    // Explicitly editing the prompt keeps the edit across repository changes and sends it.
    visual.update(|window, cx| {
        prompt_field.update(cx, |textarea, cx| {
            textarea.set_value("User custom override prompt", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        repo_field.update(cx, |input, cx| {
            input.set_value(repo_a.display().to_string(), window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let form = view.read(cx).form.as_ref().unwrap();
        assert_eq!(
            form.launch(cx).unwrap().prompt,
            "User custom override prompt"
        );
    });
}
