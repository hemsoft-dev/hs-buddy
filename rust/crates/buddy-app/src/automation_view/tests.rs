use std::collections::BTreeMap;

use crate::app::ViewTarget;
use buddy_core::automation::models::{Job, MissedPolicy, Run, Schedule, Shell, WorkerType};
use serde_json::json;

use super::forms::{DraftSpec, payload};
use super::lifecycle::wait_on_quit;
use super::render::{bounded_output, job_summary, live_output, run_output, status_label};
use super::*;
use buddy_core::config_lock::{ConfigLock, lock_dir};

fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[gpui_kit::test]
fn shell_totals_follow_unfiltered_snapshots_and_preserve_stale_counts(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut view = AutomationView::new(window, cx);
                    assert_eq!(view.status_totals(), (None, None, false));
                    // A profile failure never creates a dispatcher or a snapshot.
                    view.error = Some("Automation has not started.".into());
                    assert_eq!(view.status_totals(), (None, None, true));
                    view.error = None;
                    // A dispatcher can also fail while opening its coordinator.
                    view.snapshot.error = Some("Cannot open automation journal".into());
                    assert_eq!(view.status_totals(), (None, None, true));
                    view.snapshot.error = None;
                    assert_eq!(view.status_totals(), (None, None, false));
                    view.snapshot.connection_error = Some("Offline".into());
                    assert_eq!(view.status_totals(), (None, None, true));
                    view.snapshot = sample();
                    view.snapshot.loaded = true;
                    view.snapshot.connected = true;
                    let totals = (
                        Some(view.snapshot.jobs.len() as u64),
                        Some(view.snapshot.schedules.len() as u64),
                        false,
                    );
                    assert_eq!(view.status_totals(), totals);
                    view.snapshot.connected = false;
                    assert_eq!(view.status_totals(), (totals.0, totals.1, true));
                    view.snapshot.jobs.clear();
                    view.snapshot.schedules.clear();
                    view.snapshot.connected = true;
                    assert_eq!(view.status_totals(), (Some(0), Some(0), false));
                    for (target, expected) in [
                        (ViewTarget::AutomationSchedules, Pane::Schedules),
                        (ViewTarget::AutomationJobs, Pane::Jobs),
                        (ViewTarget::AutomationRuns, Pane::History),
                        (ViewTarget::AutomationJobs, Pane::Jobs),
                    ] {
                        // An open editor or run detail would otherwise cover the list.
                        view.form = Some(Form::new_job(None, false, window, cx));
                        view.selected_run = Some("run-1".into());
                        view.show_target(target, cx);
                        assert!(view.pane == expected);
                        assert!(view.form.is_none() && view.selected_run.is_none());
                    }
                    view
                })
            })
        }))
        .unwrap();
}

fn job_spec<'a>(original: &'a Value, target: Option<&'a str>, worker: WorkerType) -> DraftSpec<'a> {
    DraftSpec {
        kind: FormKind::Job,
        target,
        original,
        worker,
        shell: Shell::Bash,
        policy: MissedPolicy::Skip,
        enabled: true,
        job_id: None,
    }
}

#[test]
fn new_exec_job_sends_its_command_shell_and_explicit_settings() {
    let original = json!({"config":{}});
    let (kind, args) = payload(
        &job_spec(&original, None, WorkerType::Exec),
        &values(&[
            ("name", "Nightly 雪"),
            ("command", "echo 雪"),
            ("cwd", "/tmp/work"),
            ("timeout", "60000"),
            ("env", r#"{"GREETING":"hi"}"#),
        ]),
    )
    .unwrap();
    assert_eq!(kind, ChangeKind::CreateJob);
    assert_eq!(
        args,
        json!({"name":"Nightly 雪","description":"","workerType":"exec","config":{
            "command":"echo 雪","cwd":"/tmp/work","timeout":60000.0,"env":{"GREETING":"hi"},"shell":"bash"}})
    );
}

#[test]
fn clearing_an_existing_environment_sends_an_explicit_empty_object() {
    // jobs:update keeps an omitted env, so omission would silently keep it.
    let original = json!({"_id":"job-1","config":{"command":"x","env":{"TOKEN_NAME":"value"}}});
    let (_, args) = payload(
        &job_spec(&original, Some("job-1"), WorkerType::Exec),
        &values(&[("name", "n"), ("command", "x"), ("env", "")]),
    )
    .unwrap();
    assert_eq!(args["config"]["env"], json!({}));
}

#[test]
fn editing_keeps_unedited_server_fields_and_removes_cleared_ones() {
    let original = json!({"_id":"job-1","name":"Old","workerType":"ai",
        "config":{"prompt":"old","model":"m","maxTokens":22.0,"temperature":0.5,"repoOwner":"o","repoName":"r"}});
    let (kind, args) = payload(
        &job_spec(&original, Some("job-1"), WorkerType::Ai),
        &values(&[
            ("name", "New"),
            ("prompt", "Summarize"),
            ("model", ""),
            ("repository", ""),
        ]),
    )
    .unwrap();
    assert_eq!(kind, ChangeKind::UpdateJob);
    assert_eq!(args["id"], "job-1");
    assert_eq!(
        args["config"],
        json!({"prompt":"Summarize","maxTokens":22.0,"temperature":0.5}),
        "AI jobs keep their tuning fields and never gain a shell"
    );
}

#[test]
fn target_repository_is_owner_slash_name() {
    let original = json!({"config":{}});
    let spec = job_spec(&original, None, WorkerType::Ai);
    let (_, args) = payload(
        &spec,
        &values(&[
            ("name", "n"),
            ("prompt", "p"),
            ("repository", "hemsoft-dev/hs-buddy"),
        ]),
    )
    .unwrap();
    assert_eq!(args["config"]["repoOwner"], "hemsoft-dev");
    assert_eq!(args["config"]["repoName"], "hs-buddy");
    for invalid in ["no-slash", "a/b/c", "/name", "owner/"] {
        assert!(
            payload(
                &spec,
                &values(&[("name", "n"), ("prompt", "p"), ("repository", invalid)])
            )
            .is_err(),
            "{invalid} must be rejected"
        );
    }
}

#[test]
fn invalid_drafts_explain_the_problem_and_send_nothing() {
    let original = json!({"config":{}});
    let exec = job_spec(&original, None, WorkerType::Exec);
    for (pairs, message) in [
        (vec![("name", ""), ("command", "x")], "Enter a name"),
        (vec![("name", "n")], "Enter command"),
        (
            vec![("name", "n"), ("command", "x"), ("timeout", "1.5")],
            "Timeout must be",
        ),
        (
            vec![("name", "n"), ("command", "x"), ("timeout", "0")],
            "Timeout must be",
        ),
        (
            vec![("name", "n"), ("command", "x"), ("env", r#"{"A":1}"#)],
            "Environment must be",
        ),
        (
            vec![("name", "n"), ("command", "x"), ("env", r#"{"A=B":"c"}"#)],
            "Environment must be",
        ),
        (
            vec![("name", "n"), ("command", "x"), ("inputParams", "{}")],
            "Input parameters must be",
        ),
        (
            vec![("name", "n"), ("command", "x"), ("params", "{")],
            "params must contain valid JSON",
        ),
    ] {
        let error = payload(&exec, &values(&pairs)).unwrap_err();
        assert!(error.starts_with(message), "{error}");
    }
    let skill = job_spec(&original, None, WorkerType::Skill);
    assert!(
        payload(&skill, &values(&[("name", "n")]))
            .unwrap_err()
            .contains("skillName")
    );
}

#[test]
fn schedules_send_explicit_state_and_bind_a_job_only_on_create() {
    let original = json!({});
    let mut spec = DraftSpec {
        kind: FormKind::Schedule,
        target: None,
        original: &original,
        worker: WorkerType::Exec,
        shell: Shell::Bash,
        policy: MissedPolicy::Catchup,
        enabled: false,
        job_id: None,
    };
    let fields = values(&[
        ("name", "Weekdays"),
        ("cron", "0 9 * * 1-5"),
        ("timezone", "America/New_York"),
        ("params", r#"{"limit":3}"#),
    ]);
    assert_eq!(
        payload(&spec, &fields).unwrap_err(),
        "Choose a job for this schedule."
    );
    spec.job_id = Some("job-1");
    let (kind, args) = payload(&spec, &fields).unwrap();
    assert_eq!(kind, ChangeKind::CreateSchedule);
    assert_eq!(
        args,
        json!({"name":"Weekdays","description":"","jobId":"job-1","cron":"0 9 * * 1-5",
            "timezone":"America/New_York","enabled":false,"missedPolicy":"catchup","params":{"limit":3}})
    );
    spec.target = Some("schedule-1");
    let (kind, args) = payload(&spec, &fields).unwrap();
    assert_eq!(kind, ChangeKind::UpdateSchedule);
    assert!(args.get("jobId").is_none());
    assert_eq!(args["id"], "schedule-1");
    assert!(
        payload(
            &spec,
            &values(&[("name", "n"), ("cron", ""), ("timezone", "UTC")])
        )
        .is_err()
    );
}

#[test]
fn live_output_is_keyed_by_the_active_run_not_by_its_stdout() {
    assert_eq!(
        live_output(
            Some("run-1".into()),
            Some((
                "NATIVESTARTED
"
                .into(),
                String::new()
            ))
        ),
        Some((
            "run-1".into(),
            "NATIVESTARTED
"
            .into()
        ))
    );
    assert_eq!(
        live_output(Some("run-1".into()), Some(("out".into(), "warn".into()))),
        Some((
            "run-1".into(),
            "out

Standard error:
warn"
                .into()
        ))
    );
    assert_eq!(live_output(None, Some(("out".into(), String::new()))), None);
}

#[test]
fn stored_command_output_shows_stdout_then_stderr() {
    let run: Run = serde_json::from_value(
        json!({"_id":"r","jobId":"j","status":"failed","startedAt":1.0,
        "output":{"stdout":"done 雪","stderr":"","exitCode":0,"stdoutTruncated":false}}),
    )
    .unwrap();
    assert_eq!(run_output(&run).unwrap(), "done 雪");
    let run: Run = serde_json::from_value(
        json!({"_id":"r","jobId":"j","status":"failed","startedAt":1.0,
        "output":{"stdout":"","stderr":"boom"}}),
    )
    .unwrap();
    assert_eq!(
        run_output(&run).unwrap(),
        "Standard error:
boom"
    );
}

#[test]
fn clearing_existing_schedule_parameters_sends_null() {
    let original = json!({"_id":"schedule-1","params":{"limit":3}});
    let spec = DraftSpec {
        kind: FormKind::Schedule,
        target: Some("schedule-1"),
        original: &original,
        worker: WorkerType::Exec,
        shell: Shell::Bash,
        policy: MissedPolicy::Skip,
        enabled: true,
        job_id: None,
    };
    let fields = values(&[
        ("name", "n"),
        ("cron", "0 9 * * *"),
        ("timezone", "UTC"),
        ("params", ""),
    ]);
    let (_, args) = payload(&spec, &fields).unwrap();
    assert_eq!(args.get("params"), Some(&Value::Null));
    let fresh = json!({"_id":"schedule-1"});
    let (_, args) = payload(
        &DraftSpec {
            original: &fresh,
            ..spec
        },
        &fields,
    )
    .unwrap();
    assert!(args.get("params").is_none(), "nothing to clear");
}

#[test]
fn an_empty_account_setting_looks_up_the_active_gh_account_with_bounded_caching() {
    use super::service::lookup_due;
    use std::time::{Duration, Instant};
    let start = Instant::now();
    assert!(
        lookup_due(None, start),
        "the first dispatch resolves the active account"
    );
    let signed_in = (Some("HemSoft".to_owned()), start);
    assert!(!lookup_due(
        Some(&signed_in),
        start + Duration::from_secs(299)
    ));
    assert!(lookup_due(
        Some(&signed_in),
        start + Duration::from_secs(300)
    ));
    let signed_out = (None, start);
    assert!(!lookup_due(
        Some(&signed_out),
        start + Duration::from_secs(29)
    ));
    assert!(lookup_due(
        Some(&signed_out),
        start + Duration::from_secs(30)
    ));
}

#[test]
fn long_output_keeps_its_end_on_a_character_boundary() {
    let short = "done";
    assert_eq!(bounded_output(short), (short.to_owned(), false));
    let long = format!("start{}雪end", "x".repeat(16 * 1024));
    let (shown, cut) = bounded_output(&long);
    assert!(cut);
    assert!(shown.ends_with("雪end"));
    assert!(shown.len() <= 16 * 1024);
}

#[test]
fn summaries_show_one_line_of_the_job() {
    let job: Job = serde_json::from_value(json!({"_id":"j","name":"n","workerType":"exec",
        "config":{"command":"first line\nsecond"}}))
    .unwrap();
    assert_eq!(job_summary(&job), "first line…");
    let skill: Job = serde_json::from_value(json!({"_id":"j","name":"n","workerType":"skill",
        "config":{"skillName":"todoist","action":"sync"}}))
    .unwrap();
    assert_eq!(job_summary(&skill), "todoist · sync");
}

#[test]
fn run_output_shows_text_as_is_and_structures_as_json() {
    let mut run: Run = serde_json::from_value(json!({"_id":"r","jobId":"j","status":"completed",
        "startedAt":1.0,"output":"plain 雪"}))
    .unwrap();
    assert_eq!(run_output(&run).unwrap(), "plain 雪");
    run.output = Some(json!({"count":2}));
    assert_eq!(run_output(&run).unwrap(), "{\n  \"count\": 2\n}");
    run.output = None;
    assert!(run_output(&run).is_none());
    assert_eq!(status_label(RunStatus::Pending), "Queued");
}

fn setup(cx: &mut gpui_kit::TestAppContext) -> Entity<AutomationView> {
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            // No Runtime: the view never starts a dispatcher or reaches a backend.
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| AutomationView::new(window, cx))
            })
        }))
        .unwrap();
    view
}

fn sample() -> Snapshot {
    let job: Job = serde_json::from_value(
        json!({"_id":"job-1","name":"Daily report","workerType":"exec",
        "config":{"command":"echo report"}}),
    )
    .unwrap();
    let schedule: Schedule =
        serde_json::from_value(json!({"_id":"s-1","jobId":"job-1","name":"Weekdays",
        "cron":"0 9 * * 1-5","enabled":true,"missedPolicy":"skip"}))
        .unwrap();
    let run: Run = serde_json::from_value(
        json!({"_id":"run-1","jobId":"job-1","status":"running","startedAt":1.0}),
    )
    .unwrap();
    Snapshot {
        jobs: vec![job],
        schedules: vec![schedule],
        runs: vec![run],
        loaded: true,
        connected: true,
        output: Some(("run-1".into(), "partial 雪".into())),
        sequence: 1,
        ..Snapshot::default()
    }
}

#[gpui_kit::test]
fn every_pane_renders_loaded_data_without_a_backend(cx: &mut gpui_kit::TestAppContext) {
    let view = setup(cx);
    for pane in [Pane::Jobs, Pane::Schedules, Pane::History] {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.snapshot = sample();
                view.pane = pane;
                view.selected_run = Some("run-1".into());
                cx.notify();
            })
        });
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn an_operation_in_flight_locks_further_changes(cx: &mut gpui_kit::TestAppContext) {
    let view = setup(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.snapshot = sample();
            assert!(!view.locked());
            view.busy = true;
            assert!(
                view.locked(),
                "An operation in flight locks further changes"
            );
            view.busy = false;
            cx.notify();
        })
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_stored_schedule_without_a_timezone_edits_in_the_backend_default(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (window, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| AutomationView::new(window, cx))
            })
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    let schedule: Schedule =
        serde_json::from_value(json!({"_id":"s-1","jobId":"job-1","name":"Old",
        "cron":"0 9 * * *","enabled":true,"missedPolicy":"skip"}))
        .unwrap();
    let (timezone, arguments) = visual.update(|window, cx| {
        view.update(cx, |_, cx| {
            let form = Form::new_schedule(Some(&schedule), None, &[], window, cx);
            let timezone = form.fields["timezone"].read(cx).value().to_string();
            (timezone, form.arguments(cx))
        })
    });
    assert_eq!(timezone, "America/New_York");
    let (kind, args) = arguments.unwrap();
    assert_eq!(kind, ChangeKind::UpdateSchedule);
    assert_eq!(args["timezone"], "America/New_York");
}

#[test]
fn clearing_existing_input_parameters_sends_an_empty_list() {
    let original = json!({"_id":"job-1","config":{"command":"x"},"inputParams":[{"name":"a","type":"string","required":true}]});
    let fields = values(&[("name", "n"), ("command", "x"), ("inputParams", "")]);
    let (_, args) = payload(
        &job_spec(&original, Some("job-1"), WorkerType::Exec),
        &fields,
    )
    .unwrap();
    assert_eq!(args["inputParams"], json!([]));
    let (_, args) = payload(&job_spec(&original, None, WorkerType::Exec), &fields).unwrap();
    assert!(
        args.get("inputParams").is_none(),
        "a new job has nothing to clear"
    );
}

#[gpui_kit::test]
fn a_stuck_run_outside_recent_history_still_offers_cancellation(cx: &mut gpui_kit::TestAppContext) {
    let (window, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| AutomationView::new(window, cx))
            })
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            // The recent-history list no longer contains the restored request's run.
            view.snapshot = Snapshot {
                phase: buddy_core::automation::engine::Phase::Attention,
                active_run: Some("old-run".into()),
                ..sample()
            };
            view.pane = Pane::History;
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual
            .debug_bounds("automation-dispatch-recovery")
            .is_some()
    );
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot.phase = buddy_core::automation::engine::Phase::Running;
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual
            .debug_bounds("automation-dispatch-recovery")
            .is_none()
    );
}

#[gpui_kit::test]
fn the_job_editor_keeps_save_inside_a_compact_window(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{Bounds, Point, WindowBounds, WindowOptions, px, size};
    // A long command form once pushed Save below a 1044x788 window (#853 Windows run).
    let (window, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::default(),
                        size: size(px(900.), px(650.)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| AutomationView::new(window, cx)),
            )
        }))
        .unwrap();
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.snapshot = sample();
            view.form = Some(Form::new_job(None, false, window, cx));
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let actions = visual.debug_bounds("automation-editor-actions").unwrap();
    assert!(
        actions.bottom() <= px(650.),
        "Save and Close must be visible without scrolling: {actions:?}"
    );
}

#[test]
fn each_confirmed_change_reports_what_it_did() {
    use super::service::save_notice;
    assert_eq!(
        save_notice(ChangeKind::DeleteJob, &json!({"id":"j"})),
        "Job deleted."
    );
    assert_eq!(
        save_notice(ChangeKind::DeleteSchedule, &json!({"id":"s"})),
        "Schedule deleted."
    );
    assert_eq!(
        save_notice(
            ChangeKind::UpdateSchedule,
            &json!({"id":"s","enabled":false})
        ),
        "Schedule paused."
    );
    assert_eq!(
        save_notice(
            ChangeKind::UpdateSchedule,
            &json!({"id":"s","enabled":true})
        ),
        "Schedule enabled."
    );
    assert_eq!(
        save_notice(
            ChangeKind::UpdateSchedule,
            &json!({"id":"s","enabled":true,"name":"n"})
        ),
        "Schedule saved."
    );
    assert_eq!(
        save_notice(ChangeKind::CreateJob, &json!({})),
        "Job created."
    );
}

#[test]
fn the_editor_applies_the_worker_environment_limits() {
    let original = json!({"config":{}});
    let spec = job_spec(&original, None, WorkerType::Exec);
    let many: serde_json::Map<String, Value> =
        (0..1025).map(|i| (format!("V{i}"), json!("x"))).collect();
    let large = json!({"BIG": "x".repeat(64 * 1024)});
    for env in [Value::Object(many), large] {
        let error = payload(
            &spec,
            &values(&[("name", "n"), ("command", "x"), ("env", &env.to_string())]),
        )
        .unwrap_err();
        assert!(error.starts_with("Environment allows at most"), "{error}");
    }
    let fits = json!({"OK": "x".repeat(1000)}).to_string();
    assert!(
        payload(
            &spec,
            &values(&[("name", "n"), ("command", "x"), ("env", &fits)])
        )
        .is_ok()
    );
}

#[test]
fn an_unchanged_tick_does_not_advance_the_redraw_sequence() {
    use super::service::publish_into;
    let target = std::sync::Mutex::new(Snapshot::default());
    assert!(publish_into(&target, sample()), "new data redraws");
    let first = target.lock().unwrap().sequence;
    assert!(
        !publish_into(&target, sample()),
        "an idle tick changes nothing"
    );
    assert_eq!(target.lock().unwrap().sequence, first);
    let mut running = sample();
    running.output = Some(("run-1".into(), "more output".into()));
    assert!(publish_into(&target, running));
    assert_eq!(target.lock().unwrap().sequence, first + 1);
}

// Quit-wait tests on GPUI's real `App::shutdown`. Every block keeps the real wait, with a fixed
// tick budget in place of the random default, so a pass cannot depend on the budget drawn.
const QUIT_TICKS: usize = 1000;

async fn yield_once() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut yielded, true) {
            std::task::Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await;
}

/// A coordinator stand-in on the real task path: it holds a real config lock until it is told
/// to stop or its senders are gone, then needs `work` more polls before it lets go.
fn lock_holder(
    cx: &gpui_kit::TestAppContext,
    config: &std::path::Path,
    work: usize,
) -> (Handle, Completion) {
    let lock = ConfigLock::acquire(config, std::time::Duration::ZERO)
        .unwrap()
        .unwrap();
    Handle::spawn(
        &Runtime::for_test(cx.executor()),
        move |mut commands, _| async move {
            while let Some(envelope) = commands.recv().await {
                if matches!(envelope.command, Command::Stop) {
                    break;
                }
            }
            for _ in 0..work {
                yield_once().await;
            }
            drop(lock);
        },
    )
}

fn open_view(
    cx: &mut gpui_kit::TestAppContext,
) -> (gpui_kit::AnyWindowHandle, Entity<AutomationView>) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| AutomationView::new(window, cx))
            })
        }))
        .unwrap()
}

fn init_views(cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
    });
}

fn release_view(
    cx: &mut gpui_kit::TestAppContext,
    window: gpui_kit::AnyWindowHandle,
    view: Entity<AutomationView>,
) {
    let released = view.downgrade();
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|window, _| window.remove_window());
    drop(view);
    visual.run_until_parked();
    assert!(released.upgrade().is_none(), "the view is gone before quit");
}

#[gpui_kit::test]
fn quitting_waits_until_the_coordinator_has_released_its_lock(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().set_block_on_ticks(QUIT_TICKS..=QUIT_TICKS);
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.json");
    let (handle, completion) = lock_holder(cx, &config, 4);
    cx.update(|cx| wait_on_quit(cx, handle, completion));
    assert!(lock_dir(&config).exists());

    cx.update(|cx| cx.shutdown());

    assert!(!lock_dir(&config).exists(), "quit returned inside the lock");
}

#[gpui_kit::test]
fn quitting_still_waits_after_the_starting_view_is_released(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().set_block_on_ticks(QUIT_TICKS..=QUIT_TICKS);
    init_views(cx);
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.json");
    let (handle, completion) = lock_holder(cx, &config, 4);
    let (window, view) = open_view(cx);
    cx.update(|cx| view.update(cx, |view, cx| view.adopt_started(handle, completion, cx)));
    release_view(cx, window, view);
    assert!(lock_dir(&config).exists());

    cx.update(|cx| cx.shutdown());

    assert!(!lock_dir(&config).exists(), "quit returned inside the lock");
}

#[gpui_kit::test]
fn reusing_the_coordinator_adds_no_second_quit_hook(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().set_block_on_ticks(QUIT_TICKS..=QUIT_TICKS);
    init_views(cx);
    cx.update(|cx| cx.set_global(Runtime::for_test(cx.background_executor().clone())));
    let stops = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = stops.clone();
    let (handle, completion) = Handle::spawn(
        &Runtime::for_test(cx.executor()),
        move |mut commands, _| async move {
            while let Some(envelope) = commands.recv().await {
                if matches!(envelope.command, Command::Stop) {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    break;
                }
            }
            // Every hook runs before quit polls this task, so all of their Stops are queued.
            while let Ok(envelope) = commands.try_recv() {
                if matches!(envelope.command, Command::Stop) {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
        },
    );
    let (_, first) = open_view(cx);
    let (_, second) = open_view(cx);
    cx.update(|cx| first.update(cx, |view, cx| view.adopt_started(handle, completion, cx)));
    cx.update(|cx| second.update(cx, |view, cx| view.start(cx)));
    assert!(cx.update(|cx| second.read(cx).handle.is_some()));

    cx.update(|cx| cx.shutdown());

    assert_eq!(stops.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// The limit this change keeps: a coordinator busy past the wait can still outlive quit.
#[gpui_kit::test]
fn a_coordinator_busy_past_the_quit_wait_can_still_outlive_it(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().set_block_on_ticks(1..=1);
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.json");
    let (handle, completion) = lock_holder(cx, &config, 64);
    cx.update(|cx| wait_on_quit(cx, handle, completion));

    cx.update(|cx| cx.shutdown());

    assert!(lock_dir(&config).exists());
    cx.run_until_parked();
    assert!(!lock_dir(&config).exists());
}

/// Negative control: the removed hook's shape on the same rig returns inside the lock.
#[gpui_kit::test]
fn control_a_quit_hook_that_waits_for_nothing_returns_inside_the_lock(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.executor().set_block_on_ticks(QUIT_TICKS..=QUIT_TICKS);
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.json");
    let (handle, _completion) = lock_holder(cx, &config, 4);
    cx.update(|cx| {
        cx.on_app_quit(move |_| {
            handle.send(Command::Stop);
            std::future::ready(())
        })
        .detach();
    });

    cx.update(|cx| cx.shutdown());

    assert!(lock_dir(&config).exists());
    cx.run_until_parked();
    assert!(!lock_dir(&config).exists());
}

/// Negative control: the removed per-view hook never runs once its view is released.
#[gpui_kit::test]
fn control_a_per_view_quit_hook_is_gone_with_its_view(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().set_block_on_ticks(QUIT_TICKS..=QUIT_TICKS);
    init_views(cx);
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.json");
    let (handle, _completion) = lock_holder(cx, &config, 0);
    let (window, view) = open_view(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.handle = Some(handle.clone());
            cx.on_app_quit(|this, _| {
                if let Some(handle) = &this.handle {
                    handle.send(Command::Stop);
                }
                std::future::ready(())
            })
            .detach();
        })
    });
    release_view(cx, window, view);

    cx.update(|cx| cx.shutdown());
    cx.run_until_parked();

    assert!(lock_dir(&config).exists(), "no Stop reached the worker");
    drop(handle);
    cx.run_until_parked();
    assert!(!lock_dir(&config).exists());
}

#[test]
fn a_cleanup_reports_its_count_or_why_nothing_is_known_and_is_never_resent() {
    use super::service::cleanup_outcome;
    use buddy_core::automation::backend::{Cleanup, Error};
    let done = |deleted, more| cleanup_outcome(Ok(Cleanup { deleted, more })).unwrap();
    assert_eq!(done(0, false), "Cleaned up 0 old runs.");
    assert_eq!(done(1, false), "Cleaned up 1 old run.");
    assert_eq!(done(12, false), "Cleaned up 12 old runs.");
    // One request deletes at most a batch and says when older runs remain.
    assert_eq!(
        done(500, true),
        "Cleaned up 500 old runs. Older runs remain; clean up again to continue."
    );
    for error in [Error::Unavailable, Error::Rejected] {
        assert!(
            cleanup_outcome(Err(error))
                .unwrap_err()
                .contains("No runs were deleted.")
        );
    }
    for error in [Error::UnknownWrite, Error::InvalidResponse] {
        assert!(
            cleanup_outcome(Err(error))
                .unwrap_err()
                .contains("sent once and is not sent again")
        );
    }
}

#[test]
fn recent_schedule_runs_read_like_electrons_detail_rows() {
    use super::schedules::recent_run_parts;
    let now = 1_800_000_000_000.0;
    let run: Run = serde_json::from_value(json!({"_id":"r","jobId":"j","scheduleId":"s",
        "status":"completed","startedAt":now - 3.0 * 3_600_000.0 - 120_000.0,
        "triggeredBy":"schedule","duration":12_449.0}))
    .unwrap();
    assert_eq!(
        recent_run_parts(&run, now),
        [
            "completed",
            "schedule",
            "3 hours and 2 minutes ago",
            "12.4s"
        ]
    );
    // No duration yet, an older run without `triggeredBy`, and a clock behind the server.
    let run: Run = serde_json::from_value(
        json!({"_id":"r","jobId":"j","status":"running","startedAt":now + 5_000.0}),
    )
    .unwrap();
    assert_eq!(
        recent_run_parts(&run, now),
        ["running", "manual", "just now"]
    );
}

fn open_drawn(
    cx: &mut gpui_kit::TestAppContext,
) -> (gpui_kit::AnyWindowHandle, Entity<AutomationView>) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&buddy_core::config::AppConfig::default(), cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| AutomationView::new(window, cx))
            })
        }))
        .unwrap()
}

fn half_hourly() -> Schedule {
    // Every half hour, so a three-day forecast is never empty.
    serde_json::from_value(json!({"_id":"s-2","jobId":"job-1","name":"Half hourly",
        "cron":"*/30 * * * *","timezone":"UTC","enabled":true,"missedPolicy":"skip"}))
    .unwrap()
}

#[gpui_kit::test]
fn a_forecast_occurrence_opens_its_schedule_detail_with_recent_runs(
    cx: &mut gpui_kit::TestAppContext,
) {
    use super::service::ScheduleRuns;
    let (window, view) = open_drawn(cx);
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot = sample();
            view.snapshot.schedules.push(half_hourly());
            view.select_pane(Pane::Schedules, cx);
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-forecast").is_some());
    assert!(visual.debug_bounds("automation-forecast-summary").is_some());
    let row = visual
        .debug_bounds("automation-forecast-row-0")
        .expect("a half-hourly schedule has a forecast row");
    visual.simulate_click(row.center(), gpui_kit::Modifiers::default());
    let (detail, key, label) = visual.update(|_, cx| {
        let state = view.read(cx);
        let destination = state.destination(view.clone(), cx);
        (
            state.schedule_detail.clone(),
            destination.key,
            destination.label,
        )
    });
    // Both schedules run at :00 or :30 UTC; the half-hourly one is never later.
    assert!(detail.is_some());
    let name = if detail.as_deref() == Some("s-2") {
        "Half hourly"
    } else {
        "Weekdays"
    };
    assert_eq!(label, format!("Schedule: {name}"));
    assert!(key.ends_with(&format!(":schedule:{}", detail.clone().unwrap())));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-schedule-detail").is_some());
    assert!(visual.debug_bounds("automation-forecast").is_none());
    // The coordinator's answer for this schedule lists its runs.
    let run: Run = serde_json::from_value(json!({"_id":"run-9","jobId":"job-1",
        "scheduleId":detail.clone().unwrap(),"status":"failed","startedAt":1.0}))
    .unwrap();
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot.schedule_runs = Some(ScheduleRuns {
                schedule_id: detail.clone().unwrap(),
                runs: Some(vec![run]),
                error: None,
            });
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-schedule-run-0").is_some());
    // Another list leaves the detail.
    visual.update(|_, cx| view.update(cx, |view, cx| view.select_pane(Pane::History, cx)));
    assert!(visual.update(|_, cx| view.read(cx).schedule_detail.is_none()));
}

#[gpui_kit::test]
fn run_cleanup_waits_for_confirmation_and_closes_when_sent(cx: &mut gpui_kit::TestAppContext) {
    let (window, view) = open_drawn(cx);
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot = sample();
            view.select_pane(Pane::History, cx);
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual
            .debug_bounds("automation-cleanup-confirmation")
            .is_none()
    );
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.cleanup_confirm = true;
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual
            .debug_bounds("automation-cleanup-confirmation")
            .is_some()
    );
    // Leaving History drops an unconfirmed cleanup.
    visual.update(|_, cx| view.update(cx, |view, cx| view.select_pane(Pane::Jobs, cx)));
    assert!(visual.update(|_, cx| !view.read(cx).cleanup_confirm));
    // So does leaving it through the shell sidebar.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.select_pane(Pane::History, cx);
            view.cleanup_confirm = true;
            cx.notify();
        })
    });
    let opens = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let counter = opens.clone();
    visual.update(|_, cx| {
        cx.set_global(crate::view_activity::ViewOpens(std::rc::Rc::new(
            move |_| counter.set(counter.get() + 1),
        )))
    });
    let jobs = visual.update(|_, cx| view.read(cx).sidebar(view.clone()).remove(0));
    visual.update(|window, cx| (jobs.destination.restore)(window, cx));
    assert_eq!(opens.get(), 0, "tab restore must not record a view open");
    visual.update(|_, cx| (jobs.on_open)(cx));
    assert_eq!(opens.get(), 1, "sidebar click must record a view open");
    assert!(visual.update(|_, cx| !view.read(cx).cleanup_confirm));
    assert!(visual.update(|_, cx| view.read(cx).pane == Pane::Jobs));
    // And going back through the shell's history to a saved Jobs tab.
    let saved = visual.update(|_, cx| view.read(cx).destination(view.clone(), cx));
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.select_pane(Pane::History, cx);
            view.cleanup_confirm = true;
            cx.notify();
        })
    });
    visual.update(|window, cx| (saved.restore)(window, cx));
    assert!(visual.update(|_, cx| !view.read(cx).cleanup_confirm));
    assert!(visual.update(|_, cx| view.read(cx).pane == Pane::Jobs));
    // Opening an editor from History drops it too, without recording a tab open
    // (matching Electron's local editor toggle inside JobDetailPanel/ScheduleDetailPanel).
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.select_pane(Pane::History, cx);
            view.cleanup_confirm = true;
            view.open_job(None, false, window, cx);
        })
    });
    assert_eq!(
        opens.get(),
        1,
        "opening an inline editor must not record an extra view open"
    );
    assert!(visual.update(|_, cx| !view.read(cx).cleanup_confirm));
    // Expanding or collapsing run output uses local state (like Electron's RunList) and does not count.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.toggle_output("run-1", cx);
            view.toggle_output("run-1", cx);
        })
    });
    assert_eq!(
        opens.get(),
        1,
        "toggling inline run output must not record a view open"
    );
    // And the prompt only ever renders over History's run list.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.form = None;
            view.select_pane(Pane::Jobs, cx);
            view.cleanup_confirm = true;
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual
            .debug_bounds("automation-cleanup-confirmation")
            .is_none()
    );
}

// Test-only state access for the root shell's real status-bar mouse tests.
impl AutomationView {
    /// A retained pane on a different list than `target` opens.
    pub(crate) fn seed_status_click_page(&mut self, target: ViewTarget, cx: &mut Context<Self>) {
        self.pane = if target == ViewTarget::AutomationRuns {
            Pane::Jobs
        } else {
            Pane::History
        };
        self.selected_run = Some("run-1".into());
        cx.notify();
    }

    pub(crate) fn assert_status_click_reset(&self, target: ViewTarget) {
        let expected = match target {
            ViewTarget::AutomationSchedules => Pane::Schedules,
            ViewTarget::AutomationRuns => Pane::History,
            _ => Pane::Jobs,
        };
        assert!(self.pane == expected);
        assert!(self.selected_run.is_none());
    }
}

/// A run expanded in History does not name the tab once Schedules shows a
/// schedule's detail.
#[gpui_kit::test]
fn the_tab_names_the_schedule_detail_over_a_run_left_expanded_in_history(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (window, view) = open_drawn(cx);
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    let label = visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot = sample();
            view.snapshot.schedules.push(half_hourly());
            view.select_pane(Pane::History, cx);
            view.selected_run = Some("r-1".into());
            view.select_pane(Pane::Schedules, cx);
            view.set_schedule_detail(Some("s-2".into()), cx);
        });
        view.read(cx).destination(view.clone(), cx).label
    });
    assert_eq!(label, "Schedule: Half hourly");
    let label = visual.update(|_, cx| {
        view.update(cx, |view, cx| view.select_pane(Pane::History, cx));
        view.read(cx).destination(view.clone(), cx).label
    });
    assert_eq!(label, "Run: r-1");
}

#[gpui_kit::test]
fn a_long_forecast_draws_a_page_of_runs_and_is_not_rebuilt_on_every_redraw(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (window, view) = open_drawn(cx);
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot = sample();
            // Every minute: 500 runs in the forecast window.
            let mut minutely = half_hourly();
            minutely.cron = "* * * * *".into();
            view.snapshot.schedules.push(minutely);
            view.select_pane(Pane::Schedules, cx);
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let shown = super::schedules::FORECAST_SHOWN;
    // Debug selectors are static strings.
    let row = |name: &str| -> &'static str { Box::leak(name.to_owned().into_boxed_str()) };
    assert!(
        visual
            .debug_bounds(row(&format!("automation-forecast-row-{}", shown - 1)))
            .is_some()
    );
    assert!(
        visual
            .debug_bounds(row(&format!("automation-forecast-row-{shown}")))
            .is_none()
    );
    let same = visual.update(|_, cx| {
        let view = view.read(cx);
        std::rc::Rc::ptr_eq(&view.forecast(cx), &view.forecast(cx))
    });
    assert!(same, "an unchanged forecast is reused");
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.forecast_shown += super::schedules::FORECAST_SHOWN;
            cx.notify();
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual
            .debug_bounds(row(&format!("automation-forecast-row-{}", 2 * shown - 1)))
            .is_some()
    );
}

/// Ten finished runs of the sample job, so the history has two pages.
fn many_runs() -> Snapshot {
    let mut snapshot = sample();
    snapshot.output = None;
    snapshot.runs = (0..10)
        .map(|index| {
            serde_json::from_value(json!({"_id":format!("run-{index}"),"jobId":"job-1",
                "status":"completed","startedAt":1.0 + f64::from(index),"duration":1500.0}))
            .unwrap()
        })
        .collect();
    snapshot
}

fn open_with_settings(
    cx: &mut gpui_kit::TestAppContext,
    config: buddy_core::config::AppConfig,
) -> (gpui_kit::AnyWindowHandle, Entity<AutomationView>) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| AutomationView::new(window, cx))
            })
        }))
        .unwrap()
}

#[gpui_kit::test]
fn run_history_shows_cards_or_a_list_and_pages_both(cx: &mut gpui_kit::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"native":{"automation":{"future":1}},"ui":{"future":7}}"#,
    )
    .unwrap();
    let (window, view) = open_with_settings(cx, buddy_core::config::AppConfig::default());
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot = many_runs();
            view.select_pane(Pane::History, cx);
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    // Electron's default is the card layout.
    assert!(visual.debug_bounds("automation-run-view").is_some());
    assert!(visual.debug_bounds("automation-run-row-7").is_some());
    assert!(visual.debug_bounds("automation-run-list").is_none());

    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.choose_run_view(ViewMode::List, Some(&path), cx);
            assert_eq!(view.run_view(cx), ViewMode::List);
        })
    });
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["native"]["automation"]["viewModes"][RUN_LIST], "list");
    assert_eq!(saved["native"]["automation"]["future"], 1);
    assert_eq!(saved["ui"]["future"], 7);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-run-list-header").is_some());
    // All 10 runs render continuously without an 8-item page break.
    assert!(visual.debug_bounds("automation-run-list-row-0").is_some());
    assert!(visual.debug_bounds("automation-run-list-row-9").is_some());
    assert!(visual.debug_bounds("automation-run-row-0").is_none());

    // The name opens the run's output beneath its row, as Electron's list row does.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.toggle_output("run-9", cx);
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-run-output").is_some());

    // Back to cards: all 10 runs and the expanded output stay shown continuously.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.choose_run_view(ViewMode::Card, Some(&path), cx)
        })
    });
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["native"]["automation"]["viewModes"][RUN_LIST], "card");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-run-row-9").is_some());
    assert!(visual.debug_bounds("automation-run-list").is_none());
    assert!(visual.debug_bounds("automation-run-output").is_some());
}

#[gpui_kit::test]
fn a_later_layout_save_takes_back_only_its_own_error(cx: &mut gpui_kit::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(&path, "{}").unwrap();
    // A config.json under a plain file cannot be locked or written.
    let blocker = directory.path().join("blocker");
    std::fs::write(&blocker, "").unwrap();
    let unwritable = blocker.join("config.json");
    let (window, view) = open_with_settings(cx, buddy_core::config::AppConfig::default());
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.choose_run_view(ViewMode::List, Some(&unwritable), cx);
            assert_eq!(view.error.as_deref(), Some(LAYOUT_NOT_SAVED));
            let other = if view.run_view(cx) == ViewMode::List {
                ViewMode::Card
            } else {
                ViewMode::List
            };
            view.choose_run_view(other, Some(&path), cx);
            assert_eq!(view.run_view(cx), other);
            assert_eq!(view.error, None);

            // Another error stays: the layout save only takes back its own.
            view.error = Some("The runs could not be loaded.".into());
            let back = if other == ViewMode::List {
                ViewMode::Card
            } else {
                ViewMode::List
            };
            view.choose_run_view(back, Some(&path), cx);
            assert_eq!(view.error.as_deref(), Some("The runs could not be loaded."));
        })
    });
}

#[gpui_kit::test]
fn a_saved_list_choice_is_shown_from_the_start(cx: &mut gpui_kit::TestAppContext) {
    let mut config = buddy_core::config::AppConfig::default();
    buddy_core::view_modes::set_local(&mut config, "automation", RUN_LIST, ViewMode::List);
    let (window, view) = open_with_settings(cx, config);
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot = sample();
            view.select_pane(Pane::History, cx);
        })
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-run-list-row-0").is_some());
}

#[gpui_kit::test]
fn the_synced_choice_seeds_only_a_device_without_one(cx: &mut gpui_kit::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(&path, "{}").unwrap();
    let (_, view) = open_with_settings(cx, buddy_core::config::AppConfig::default());
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            // No local choice: Convex's is adopted and nothing is written back.
            assert_eq!(view.adopt_run_view(ViewMode::List, Some(&path), cx), None);
            assert_eq!(view.run_view(cx), ViewMode::List);
            // A local choice wins; one that differs is returned to be written back.
            assert_eq!(
                view.adopt_run_view(ViewMode::Card, Some(&path), cx),
                Some(ViewMode::List)
            );
            assert_eq!(view.run_view(cx), ViewMode::List);
            assert_eq!(view.adopt_run_view(ViewMode::List, Some(&path), cx), None);
        })
    });
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved["native"]["automation"]["viewModes"][RUN_LIST], "list");
}

#[test]
fn hourly_cron_builder_offers_all_sixty_minutes() {
    use super::render::cron_minute_options;
    use buddy_core::automation::cron::CronFrequency;
    let hourly = cron_minute_options(CronFrequency::Hourly);
    assert_eq!(hourly.len(), 60);
    assert_eq!(hourly.first().copied(), Some(0));
    assert_eq!(hourly.last().copied(), Some(59));
    for minute in [1u8, 7, 17, 42, 59] {
        assert!(hourly.contains(&minute), "expected minute {minute}");
    }
    assert!(cron_minute_options(CronFrequency::Custom).is_empty());
}

#[gpui_kit::test]
fn continuous_jobs_schedules_and_expandable_run_output_render_beyond_old_caps(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::TestWindowExt as _;
    let (window, view) = open_drawn(cx);
    let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
    let mut snap = sample();
    snap.jobs = (0..12)
        .map(|i| {
            serde_json::from_value(json!({
                "_id": format!("job-{i}"),
                "name": format!("Job {i}"),
                "workerType": "exec",
                "config": {"command": format!("echo {i}")}
            }))
            .unwrap()
        })
        .collect();
    snap.schedules = (0..12)
        .map(|i| {
            serde_json::from_value(json!({
                "_id": format!("sched-{i}"),
                "jobId": "job-0",
                "name": format!("Schedule {i}"),
                "cron": format!("{} * * * *", i + 1),
                "enabled": true,
                "missedPolicy": "skip"
            }))
            .unwrap()
        })
        .collect();
    let long_output = format!("HEAD_MARKER_{}_TAIL_MARKER", "x".repeat(20 * 1024));
    snap.runs = vec![
        serde_json::from_value(json!({
            "_id": "run-long",
            "jobId": "job-0",
            "status": "completed",
            "startedAt": 1700000000000.0,
            "output": long_output
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "_id": "run-short",
            "jobId": "job-0",
            "status": "completed",
            "startedAt": 1699999000000.0,
            "output": "short output"
        }))
        .unwrap(),
    ];

    // Jobs: all 12 render continuously beyond the old PAGE=8 cap.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.snapshot = snap;
            view.select_pane(Pane::Jobs, cx);
        });
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-job-row-0").is_some());
    assert!(visual.debug_bounds("automation-job-row-11").is_some());

    // Schedules: all 12 render continuously beyond the old PAGE=8 cap.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| view.select_pane(Pane::Schedules, cx));
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("automation-schedule-row-0").is_some());
    assert!(visual.debug_bounds("automation-schedule-row-11").is_some());

    // Run output > 16 KB offers explicit "Show full output" expansion without dropping earlier bytes.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.select_pane(Pane::History, cx);
            view.toggle_output("run-long", cx);
        });
    });
    visual.update(|window, cx| {
        window.render_frame(cx);
        let (preview, cut, total_len) = view
            .read(cx)
            .run_output_text(&view.read(cx).snapshot.runs[0]);
        assert!(cut);
        assert!(total_len > 20 * 1024);
        assert!(!preview.contains("HEAD_MARKER_"));
        assert!(preview.contains("TAIL_MARKER"));
        assert!(
            window
                .try_find("automation-run-full-output-run-long")
                .is_none()
        );
        let toggle = window.find("automation-toggle-full-output-run-long");
        assert!(
            toggle.label().unwrap().starts_with("Show full output ("),
            "unexpected label: {:?}",
            toggle.label()
        );
        window.click("automation-toggle-full-output-run-long", cx);
        window.render_frame(cx);
        assert!(view.read(cx).expanded_outputs.contains("run-long"));
        let (full, cut_after, _) = view
            .read(cx)
            .run_output_text(&view.read(cx).snapshot.runs[0]);
        assert!(!cut_after);
        assert!(full.contains("HEAD_MARKER_"));
        assert!(full.contains("TAIL_MARKER"));
        let full_el = window.find("automation-run-full-output-run-long");
        let rendered_label = full_el.label().unwrap();
        assert!(rendered_label.contains("HEAD_MARKER_"));
        assert!(rendered_label.contains("TAIL_MARKER"));
        assert!(
            window
                .find("automation-toggle-full-output-run-long")
                .label()
                == Some("Show recent 16 KB")
        );

        // Switching to another run and returning reopens on the trailing 16 KB preview.
        view.update(cx, |view, cx| {
            view.toggle_output("run-short", cx);
            view.toggle_output("run-long", cx);
        });
        window.render_frame(cx);
        assert!(!view.read(cx).expanded_outputs.contains("run-long"));
        assert!(
            window
                .try_find("automation-run-full-output-run-long")
                .is_none()
        );

        // Expanding again and navigating via show_target also clears expanded state.
        window.click("automation-toggle-full-output-run-long", cx);
        window.render_frame(cx);
        assert!(view.read(cx).expanded_outputs.contains("run-long"));
        view.update(cx, |view, cx| {
            view.show_target(crate::app::ViewTarget::AutomationJobs, cx);
        });
        assert!(view.read(cx).expanded_outputs.is_empty());
    });
}
