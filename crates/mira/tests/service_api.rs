use mira::{lyra::daemon, service};

#[test]
fn legacy_and_service_paths_share_types() {
    let options: service::ClipboardOptions =
        daemon::ClipboardMode::new(true, false).with_files(None);
    let _: daemon::ClipboardOptions = options;
    let event: daemon::Event = service::Event::Searching;
    assert_eq!(event, service::Event::Searching);
    let issue: service::ClipboardIssue = daemon::ClipboardIssue {
        direction: "send",
        stage: "offer",
        reason: "timeout",
    };
    let _: daemon::ClipboardIssue = issue;
    let reason: daemon::Reason = service::Reason::IdleTimeout;
    assert_eq!(reason, service::Reason::IdleTimeout);
}
