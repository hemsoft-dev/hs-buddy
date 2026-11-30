use super::*;
use crate::copilot_runs::Context;

#[test]
fn history_filters_keep_query_arguments_bounded_and_typed() {
    let (name, args) = history_request(
        &HistoryFilter::Category("pr-review".into()),
        Some("opaque-cursor"),
        10,
    )
    .unwrap();
    assert_eq!(name, "copilotNative:listResultsByCategory");
    assert_eq!(
        args,
        json!({"category":"pr-review","paginationOpts":{"numItems":10,"cursor":"opaque-cursor"}})
    );
    assert_eq!(
        history_request(
            &HistoryFilter::Status(crate::copilot_results::Status::Failed),
            None,
            1
        )
        .unwrap()
        .1["status"],
        "failed"
    );
    assert_eq!(
        history_request(&HistoryFilter::All, None, 25).unwrap().0,
        "copilotNative:listResults"
    );
    for filter in [
        HistoryFilter::Status(crate::copilot_results::Status::Unknown),
        HistoryFilter::Category(String::new()),
        HistoryFilter::Category("bad\ncategory".into()),
    ] {
        assert_eq!(history_request(&filter, None, 10), Err(Error::Rejected));
    }
    assert_eq!(
        history_request(&HistoryFilter::All, None, 0),
        Err(Error::Rejected)
    );
    assert_eq!(
        history_request(&HistoryFilter::All, Some(&"x".repeat(16 * 1024 + 1)), 10),
        Err(Error::Rejected)
    );
}

#[test]
fn review_runs_are_read_for_exactly_one_pull_request_and_bounded() {
    // The spelling is sent as given: the index compares it exactly.
    assert_eq!(
        reviews_request("Fixture-Org", "Native-Demo", 7, 25).unwrap(),
        json!({"paginationOpts":{"numItems":25,"cursor":null},"owner":"Fixture-Org","repo":"Native-Demo","prNumber":7})
    );
    for (owner, repo, number, size) in [
        ("fixture-org", "native-demo", 7, 0),
        ("fixture-org", "native-demo", 7, 26),
        ("fixture-org", "native-demo", 0, 25),
        ("../bad", "native-demo", 7, 25),
        ("fixture-org", "..", 7, 25),
    ] {
        assert_eq!(
            reviews_request(owner, repo, number, size),
            Err(Error::Rejected)
        );
    }
}

fn execution(review: Option<ReviewContext>, saved: bool) -> Execution {
    Execution::new(
        Context {
            account: "synthetic-account".into(),
            model: "gpt-4.1".into(),
            review,
        },
        "Private prompt 界".into(),
        saved,
    )
    .unwrap()
}

#[test]
fn immutable_requests_bind_the_validated_pr_snapshot() {
    let context = ReviewContext {
        repository: "owner/repo".into(),
        pull_request: 7,
        head: "a".repeat(40),
    };
    let execution = execution(Some(context.clone()), true);
    assert!(NativeRequest::new(&execution, None).is_err());
    let snapshot = ReviewSnapshot {
        account: "synthetic-account".into(),
        context,
        title: "Synthetic title".into(),
        threads: ThreadStats {
            total: 2,
            unresolved: 1,
            outdated: 0,
        },
    };
    let request = NativeRequest::new(&execution, Some(&snapshot)).unwrap();
    let wrong_account = ReviewSnapshot {
        account: "other-account".into(),
        context: snapshot.context.clone(),
        title: snapshot.title.clone(),
        threads: snapshot.threads,
    };
    assert!(matches!(
        NativeRequest::new(&execution, Some(&wrong_account)),
        Err(Failure::InvalidContext)
    ));
    assert_eq!(
        uuid::Uuid::parse_str(request.identity())
            .unwrap()
            .get_version_num(),
        4
    );
    assert_eq!(request.arguments["prompt"], "Private prompt 界");
    assert_eq!(request.arguments["review"]["head"], "a".repeat(40));
    assert_eq!(request.arguments["review"]["threadStats"]["total"], 2);
    assert_eq!(
        request.identity(),
        request.arguments["requestId"].as_str().unwrap()
    );
}

#[test]
fn unsaved_or_already_started_execution_cannot_create_another_record() {
    assert!(NativeRequest::new(&execution(None, false), None).is_err());
    let mut execution = execution(None, true);
    assert!(execution.record_created(execution.key(), "result-1".into()));
    assert!(NativeRequest::new(&execution, None).is_err());
}

#[test]
fn malformed_or_conflicting_creation_receipts_are_rejected() {
    for value in [
        json!(null),
        json!({"id":"","created":true,"status":"pending"}),
        json!({"id":"a","created":true,"status":"running"}),
        json!({"id":"a","created":true,"status":"future"}),
        json!({"id":"a\n","created":false,"status":"pending"}),
    ] {
        assert!(matches!(begin_receipt(value), Err(Error::InvalidResponse)));
    }
    for status in ["pending", "running", "completed", "failed", "deleted"] {
        let receipt =
            begin_receipt(json!({"id":"result-1","created":false,"status":status})).unwrap();
        assert!(!receipt.created);
    }
    assert!(
        begin_receipt(json!({"id":"result-1","created":true,"status":"pending"}))
            .unwrap()
            .created
    );
}

#[test]
fn only_acknowledged_running_claims_can_authorize_sending() {
    assert_eq!(
        claim_receipt(json!({"claimed":true,"status":"running"})).unwrap(),
        ClaimReceipt {
            claimed: true,
            status: RecordStatus::Running
        }
    );
    assert!(
        !claim_receipt(json!({"claimed":false,"status":"completed"}))
            .unwrap()
            .claimed
    );
    for value in [
        json!({"claimed":true,"status":"pending"}),
        json!({"claimed":"true","status":"running"}),
        json!(null),
    ] {
        assert_eq!(claim_receipt(value), Err(Error::UnknownWrite));
    }
}

#[test]
fn storage_acknowledgement_requires_matching_identity_status_and_boolean() {
    assert_eq!(
        finish_receipt(
            &json!({"id":"r","status":"completed","saved":true}),
            "r",
            false
        ),
        Ok(())
    );
    assert_eq!(
        finish_receipt(&json!({"id":"r","status":"failed","saved":true}), "r", true),
        Ok(())
    );
    for value in [
        json!({"id":"other","status":"completed","saved":true}),
        json!({"id":"r","status":"failed","saved":true}),
        json!({"id":"r","status":"completed","saved":"true"}),
        json!(null),
    ] {
        assert_eq!(finish_receipt(&value, "r", false), Err(Error::UnknownWrite));
    }
}

#[test]
fn service_errors_cannot_echo_backend_or_private_content() {
    assert_eq!(Error::from(BackendError::UnknownWrite), Error::UnknownWrite);
    assert_eq!(Error::from(BackendError::Rejected), Error::Rejected);
    assert_eq!(Error::from(BackendError::Unavailable), Error::Unavailable);
    assert_eq!(
        failure_code(Failure::AuthenticationRequired),
        "authentication-required"
    );
    assert_eq!(failure_code(Failure::SendUnknown), "delivery-unknown");
    assert_eq!(failure_code(Failure::IncompleteStream), "incomplete-stream");
    assert_eq!(failure_code(Failure::OutputLimit), "output-limit");
    assert_eq!(
        failure_code(Failure::ServiceUnavailable),
        "service-unavailable"
    );
    assert!(CopilotBackend::new("https://private:credential@example.com").is_err());
}

#[test]
fn a_saved_request_carries_the_chosen_category_or_the_result_it_re_runs() {
    use crate::copilot_results::Category;
    let category = RecordOptions {
        category: Some(Category::Documentation),
        rerun_of: None,
    };
    let request = NativeRequest::recorded(&execution(None, true), None, &category).unwrap();
    assert_eq!(request.arguments["category"], "documentation");
    assert!(request.arguments.get("rerunOf").is_none());
    let rerun = RecordOptions {
        category: None,
        rerun_of: Some("saved-result".into()),
    };
    let request = NativeRequest::recorded(&execution(None, true), None, &rerun).unwrap();
    assert_eq!(request.arguments["rerunOf"], "saved-result");
    assert!(request.arguments.get("category").is_none());
    let plain = NativeRequest::new(&execution(None, true), None).unwrap();
    assert!(plain.arguments.get("category").is_none());
    let general = RecordOptions {
        category: Some(Category::General),
        rerun_of: None,
    };
    let request = NativeRequest::recorded(&execution(None, true), None, &general).unwrap();
    assert!(
        request.arguments.get("category").is_none(),
        "the default is left to the backend"
    );
    assert!(plain.arguments.get("rerunOf").is_none());
    // A re-run keeps the saved category; a captured review is always a PR Review.
    for record in [
        RecordOptions {
            category: Some(Category::General),
            rerun_of: Some("saved-result".into()),
        },
        RecordOptions {
            category: None,
            rerun_of: Some("bad\nid".into()),
        },
    ] {
        assert!(matches!(
            NativeRequest::recorded(&execution(None, true), None, &record),
            Err(Failure::InvalidContext)
        ));
    }
    let context = ReviewContext {
        repository: "owner/repo".into(),
        pull_request: 7,
        head: "a".repeat(40),
    };
    let snapshot = ReviewSnapshot {
        account: "synthetic-account".into(),
        context: context.clone(),
        title: "Synthetic title".into(),
        threads: ThreadStats {
            total: 0,
            unresolved: 0,
            outdated: 0,
        },
    };
    let reviewed = execution(Some(context), true);
    let wrong = RecordOptions {
        category: Some(Category::CodeAnalysis),
        rerun_of: None,
    };
    assert!(NativeRequest::recorded(&reviewed, Some(&snapshot), &wrong).is_err());
    let right = RecordOptions {
        category: Some(Category::PrReview),
        rerun_of: None,
    };
    assert!(NativeRequest::recorded(&reviewed, Some(&snapshot), &right).is_ok());
}

#[test]
fn active_counts_accept_whole_non_negative_numbers_only() {
    assert_eq!(
        active_counts(&json!({"pending": 2.0, "running": 1})),
        Ok(ActiveCounts {
            pending: 2,
            running: 1
        })
    );
    assert_eq!(
        active_counts(&json!({"pending": 2, "running": 1}))
            .unwrap()
            .total(),
        3
    );
    for value in [
        json!(null),
        json!({"pending": 1}),
        json!({"pending": -1, "running": 0}),
        json!({"pending": 1.5, "running": 0}),
        json!({"pending": "1", "running": 0}),
    ] {
        assert_eq!(active_counts(&value), Err(Error::InvalidResponse));
    }
}
