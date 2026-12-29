use super::finish_login;
use std::{cell::Cell, io};

#[test]
fn opt_out_survives_enrollment_failure() {
    for (no_daemon, no_autostart) in [(true, false), (false, true)] {
        let enabled = Cell::new(true);
        let error = finish_login(
            no_daemon,
            no_autostart,
            |value| {
                enabled.set(value);
                Ok(())
            },
            || {
                assert!(!enabled.get());
                Err(io::Error::other("offline"))
            },
            || panic!("started without credentials"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("证书申请失败"));
        assert!(!enabled.get());
    }
}

#[test]
fn startup_failure_never_registers_autostart() {
    for opt_out in [true, false] {
        let change = Cell::new(None);
        let error = finish_login(
            false,
            opt_out,
            |value| {
                change.set(Some(value));
                Ok(())
            },
            || Ok(()),
            || Err(io::Error::other("startup failed")),
        )
        .unwrap_err();
        assert!(error.to_string().contains("后台启动失败"));
        assert_eq!(change.get(), opt_out.then_some(false));
    }
}

#[test]
fn successful_login_respects_each_mode() {
    for (no_daemon, no_autostart) in [(false, false), (true, false), (false, true)] {
        let started = Cell::new(false);
        let change = Cell::new(None);
        finish_login(
            no_daemon,
            no_autostart,
            |value| {
                assert_eq!(value, started.get());
                assert!(change.replace(Some(value)).is_none());
                Ok(())
            },
            || Ok(()),
            || {
                started.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(started.get(), !no_daemon);
        assert_eq!(change.get(), Some(!no_daemon && !no_autostart));
    }
}
