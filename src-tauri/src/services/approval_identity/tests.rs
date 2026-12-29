use super::*;

fn single() -> ApprovalPolicy {
    ApprovalPolicy {
        mode: ApprovalMode::Single,
        production_double_approval: true,
    }
}

fn dual() -> ApprovalPolicy {
    ApprovalPolicy {
        mode: ApprovalMode::Dual,
        production_double_approval: false,
    }
}

fn session() -> Session {
    Session {
        stamp: WindowStamp {
            window: 123,
            generation: 1,
        },
        console: 2,
        logon_time: 100,
        subject: "fixture-subject".into(),
    }
}

fn proof(change: &PolicyChange) -> Result<PolicyProof, IdentityError> {
    let now = Instant::now();
    change.issue(session(), now, session(), now + PROMPT_LIMIT)
}

fn permit(change: &PolicyChange) -> Result<CommitPermit, IdentityError> {
    proof(change)?.ready(session(), Instant::now())
}

fn unchanged(live: &Session) -> Result<WindowStamp, IdentityError> {
    Ok(live.stamp)
}

#[test]
fn proof_is_for_one_request_and_specific_settings() -> Result<(), IdentityError> {
    let change = PolicyChange::new(&single(), &dual());
    let same_values = PolicyChange::new(&single(), &dual());
    let revised = ApprovalPolicy {
        production_double_approval: true,
        ..dual()
    };
    assert_eq!(
        permit(&change)?.consume_checked(&change, &single(), &dual(), unchanged)?,
        "fixture-subject"
    );
    assert_eq!(
        permit(&change)?.consume_checked(&same_values, &single(), &dual(), unchanged),
        Err(IdentityError::Changed)
    );
    assert_eq!(
        permit(&change)?.consume_checked(&change, &dual(), &dual(), unchanged),
        Err(IdentityError::Changed)
    );
    assert_eq!(
        permit(&change)?.consume_checked(&change, &single(), &revised, unchanged),
        Err(IdentityError::Changed)
    );
    assert!(change
        .message()
        .contains("从单人（普通生产操作双人复核：开）改为双人（普通生产操作双人复核：关）"));
    Ok(())
}

#[test]
fn identity_and_main_window_must_stay_bound() {
    let change = PolicyChange::new(&single(), &dual());
    for changed in [
        Session {
            console: 3,
            ..session()
        },
        Session {
            stamp: WindowStamp {
                window: 999,
                ..session().stamp
            },
            ..session()
        },
        Session {
            logon_time: 101,
            ..session()
        },
        Session {
            subject: "another".into(),
            ..session()
        },
    ] {
        let now = Instant::now();
        assert!(matches!(
            change.issue(session(), now, changed, now + PROMPT_LIMIT),
            Err(IdentityError::Changed)
        ));
    }
}

#[test]
fn stale_or_late_positive_results_never_authorize() -> Result<(), IdentityError> {
    let change = PolicyChange::new(&single(), &dual());
    let now = Instant::now();
    assert!(matches!(
        change.issue(session(), now, session(), now),
        Err(IdentityError::Timeout)
    ));
    assert!(matches!(
        change.issue(session(), now - PROOF_LIMIT, session(), now + PROMPT_LIMIT),
        Err(IdentityError::Timeout)
    ));
    let mut expired = proof(&change)?;
    assert!(expired.expires <= Instant::now() + PROOF_LIMIT);
    expired.expires = now;
    assert!(matches!(
        expired.ready(session(), now),
        Err(IdentityError::Timeout)
    ));
    assert!(matches!(
        proof(&change)?.ready(session(), now - COMMIT_LIMIT),
        Err(IdentityError::Timeout)
    ));
    let mut ready = permit(&change)?;
    ready.expires = now;
    assert_eq!(
        ready.consume_checked(&change, &single(), &dual(), unchanged),
        Err(IdentityError::Timeout)
    );
    Ok(())
}

#[test]
fn proof_revalidates_subject_session_window_and_last_local_check() -> Result<(), IdentityError> {
    let change = PolicyChange::new(&single(), &dual());
    for live in [
        Session {
            console: 3,
            ..session()
        },
        Session {
            stamp: WindowStamp {
                window: 999,
                ..session().stamp
            },
            ..session()
        },
        Session {
            logon_time: 101,
            ..session()
        },
        Session {
            subject: "other-user".into(),
            ..session()
        },
    ] {
        assert!(matches!(
            proof(&change)?.ready(live, Instant::now()),
            Err(IdentityError::Changed)
        ));
    }
    for err in [IdentityError::NotInteractive, IdentityError::Unavailable] {
        assert_eq!(
            permit(&change)?.consume_checked(&change, &single(), &dual(), |_| Err(err)),
            Err(err)
        );
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn restored_state_does_not_restore_an_old_request() -> Result<(), IdentityError> {
    use windows::Win32::UI::WindowsAndMessaging::{WM_SHOWWINDOW, WM_WTSSESSION_CHANGE};
    let change = PolicyChange::new(&single(), &dual());
    for (message, lost, restored) in [
        (WM_WTSSESSION_CHANGE, 7, 8), // WTS_SESSION_LOCK → UNLOCK
        (WM_WTSSESSION_CHANGE, 2, 1), // WTS_CONSOLE_DISCONNECT → CONNECT
        (WM_SHOWWINDOW, 0, 1),
    ] {
        let observer = monitor::Observer::new();
        let window = session().stamp.window;
        observer.arm(window);
        let stamp = observer.stamp(window)?;
        let proof = proof(&change)?;
        let ready = permit(&change)?;
        observer.note(message, lost);
        observer.note(message, restored);
        // 除代次外所有状态完全一致。弹窗发起、等待回执、签发后或最后消费均拒绝。
        let current = observer.stamp(window)?;
        let live = || Session {
            stamp: current,
            ..session()
        };
        assert_eq!(stamp.check(Ok(current)), Err(IdentityError::Changed));
        let now = Instant::now();
        assert!(matches!(
            change.issue(session(), now, live(), now + PROMPT_LIMIT),
            Err(IdentityError::Changed)
        ));
        assert!(matches!(
            proof.ready(live(), now),
            Err(IdentityError::Changed)
        ));
        assert_eq!(
            ready.consume_checked(&change, &single(), &dual(), |_| observer.stamp(window)),
            Err(IdentityError::Changed)
        );
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn unregistered_monitor_and_recycled_window_fail_closed() -> Result<(), IdentityError> {
    use windows::Win32::UI::WindowsAndMessaging::WM_NCDESTROY;
    let change = PolicyChange::new(&single(), &dual());
    let observer = monitor::Observer::new();
    let stamp = session().stamp;
    assert_eq!(
        stamp.check(observer.stamp(stamp.window)),
        Err(IdentityError::Unavailable)
    );
    observer.arm(stamp.window);
    stamp.check(observer.stamp(stamp.window))?;
    let before_destroy = permit(&change)?;
    let before_recreate = permit(&change)?;
    observer.note(WM_NCDESTROY, 0);
    assert_eq!(
        before_destroy.consume_checked(&change, &single(), &dual(), |_| observer
            .stamp(stamp.window)),
        Err(IdentityError::Unavailable)
    );
    observer.arm(stamp.window);
    assert_eq!(
        before_recreate.consume_checked(&change, &single(), &dual(), |_| observer
            .stamp(stamp.window)),
        Err(IdentityError::Changed)
    );
    Ok(())
}

#[tokio::test]
async fn pending_and_canceled_verifications_discard_the_return_channel() {
    let change = PolicyChange::new(&single(), &dual());
    let (send, receive) = tokio::sync::oneshot::channel();
    let outcome = change
        .collect(
            async { receive.await.map_err(|_| IdentityError::Canceled) },
            Instant::now(),
        )
        .await;
    assert!(matches!(outcome, Err(IdentityError::Timeout)));
    assert!(send.send((session(), Instant::now(), session())).is_err());
    for error in [
        IdentityError::Canceled,
        IdentityError::Unsupported,
        IdentityError::Busy,
        IdentityError::Rejected,
        IdentityError::Unavailable,
        IdentityError::NotInteractive,
    ] {
        let outcome = change
            .collect(async { Err(error) }, Instant::now() + PROMPT_LIMIT)
            .await;
        assert!(matches!(outcome, Err(e) if e == error));
    }
}

#[cfg(windows)]
#[test]
fn only_windows_verified_is_success() {
    use windows::Security::Credentials::UI::UserConsentVerificationResult as Consent;
    assert_eq!(platform::verify_result(Consent::Verified), Ok(()));
    assert_eq!(
        platform::verify_result(Consent::Canceled),
        Err(IdentityError::Canceled)
    );
    assert_eq!(
        platform::verify_result(Consent::DeviceBusy),
        Err(IdentityError::Busy)
    );
    assert_eq!(
        platform::verify_result(Consent::RetriesExhausted),
        Err(IdentityError::Rejected)
    );
    for error in [
        Consent::DeviceNotPresent,
        Consent::NotConfiguredForUser,
        Consent::DisabledByPolicy,
        Consent(999),
    ] {
        assert_eq!(
            platform::verify_result(error),
            Err(IdentityError::Unavailable)
        );
    }
}

#[cfg(windows)]
#[test]
fn session_must_be_active_unlocked_and_local() {
    use windows::Win32::System::RemoteDesktop::{
        WTSActive, WTSDisconnected, WTSINFOEX_LEVEL1_W, WTS_SESSIONSTATE_UNLOCK,
    };
    let active = WTSINFOEX_LEVEL1_W {
        SessionId: 1,
        SessionState: WTSActive,
        SessionFlags: WTS_SESSIONSTATE_UNLOCK as i32,
        LogonTime: 123,
        ..Default::default()
    };
    assert!(platform::validate_console(1, active).is_ok());
    for invalid in [
        WTSINFOEX_LEVEL1_W {
            SessionId: 2,
            ..active
        },
        WTSINFOEX_LEVEL1_W {
            SessionState: WTSDisconnected,
            ..active
        },
        WTSINFOEX_LEVEL1_W {
            SessionFlags: 0,
            ..active
        },
        WTSINFOEX_LEVEL1_W {
            SessionFlags: -1,
            ..active
        },
        WTSINFOEX_LEVEL1_W {
            LogonTime: 0,
            ..active
        },
    ] {
        assert!(matches!(
            platform::validate_console(1, invalid),
            Err(IdentityError::NotInteractive)
        ));
    }
}

#[cfg(windows)]
#[test]
fn never_use_empty_truncated_or_ambiguous_session_names() {
    assert_eq!(platform::account_field(&[65, 0, 0]), Ok("A".into()));
    for field in [
        &[0, 0, 0],
        &[65, 65, 0],
        &[65, 65, 65],
        &[92, 0, 0],
        &[0xD800, 0, 0],
    ] {
        assert_eq!(
            platform::account_field(field),
            Err(IdentityError::NotInteractive)
        );
    }
}
