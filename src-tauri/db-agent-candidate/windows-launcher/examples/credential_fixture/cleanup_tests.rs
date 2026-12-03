use std::{
    cell::RefCell,
    io::Write,
    panic::{catch_unwind, panic_any, AssertUnwindSafe},
};

use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

use super::*;

const TARGET: &str = "opspub-db36b4a-cred-00000000000040008000000000000001";
const REMOVED: Attempt = Attempt {
    delete_code: 0,
    read_code: ERROR_NOT_FOUND,
};
const DENIED: Attempt = Attempt {
    delete_code: ERROR_ACCESS_DENIED,
    read_code: 0,
};

struct Substitute<'a> {
    calls: &'a RefCell<Vec<&'static str>>,
    attempts: &'a [Attempt],
    recovery: &'a Path,
    index: usize,
}

impl Store for Substitute<'_> {
    fn create(&mut self) -> io::Result<()> {
        assert_eq!(
            fs::read_to_string(self.recovery)?,
            format!("target={TARGET}\ncredential_type=generic\npersist=session\n")
        );
        self.calls.borrow_mut().push("create");
        Ok(())
    }

    fn delete(&mut self) -> u32 {
        self.calls.borrow_mut().push("delete");
        self.attempts[self.index].delete_code
    }

    fn read(&mut self) -> u32 {
        self.calls.borrow_mut().push("read");
        let code = self.attempts[self.index].read_code;
        self.index += 1;
        code
    }
}

struct BrokenOutput;

impl Write for BrokenOutput {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn exercise(
    attempts: &[Attempt],
    observe: impl FnOnce() -> io::Result<()>,
    report: impl FnOnce(&[Attempt]) -> io::Result<()>,
) -> io::Result<(io::Result<()>, Vec<&'static str>, Option<String>)> {
    let tmp = tempfile::tempdir()?;
    let recovery = tmp.path().join("recovery.txt");
    let calls = RefCell::new(Vec::new());
    let store = Substitute {
        calls: &calls,
        attempts,
        recovery: &recovery,
        index: 0,
    };
    let result = with_credential(store, &recovery, TARGET, observe, report);
    let record = recovery
        .try_exists()?
        .then(|| fs::read_to_string(recovery))
        .transpose()?;
    Ok((result, calls.into_inner(), record))
}

#[test]
fn output_failure_does_not_skip_cleanup() -> io::Result<()> {
    let (result, calls, record) = exercise(
        &[REMOVED],
        || writeln!(BrokenOutput, "created"),
        |attempts| {
            assert_eq!(attempts, [REMOVED]);
            writeln!(BrokenOutput, "cleaned")
        },
    )?;
    assert_eq!(
        result.err().map(|error| error.kind()),
        Some(io::ErrorKind::BrokenPipe)
    );
    assert_eq!(calls, ["create", "delete", "read"]);
    assert!(record.is_none());
    Ok(())
}

#[test]
fn probe_failure_does_not_skip_independent_readback() -> io::Result<()> {
    let (result, calls, record) = exercise(
        &[REMOVED],
        || Err(io::Error::other("probe failed")),
        |attempts| {
            assert_eq!(attempts, [REMOVED]);
            Ok(())
        },
    )?;
    assert_eq!(
        result.err().map(|error| error.to_string()).as_deref(),
        Some("probe failed")
    );
    assert_eq!(calls, ["create", "delete", "read"]);
    assert!(record.is_none());
    Ok(())
}

#[test]
fn transient_delete_failure_is_compensated() -> io::Result<()> {
    let plan = [DENIED, REMOVED];
    let (result, calls, record) = exercise(
        &plan,
        || Ok(()),
        |attempts| {
            assert_eq!(attempts, plan);
            Ok(())
        },
    )?;
    result?;
    assert_eq!(calls, ["create", "delete", "read", "delete", "read"]);
    assert!(record.is_none());
    Ok(())
}

#[test]
fn persistent_delete_failure_retains_exact_record_with_broken_output() -> io::Result<()> {
    let plan = [DENIED, DENIED];
    let (result, calls, record) = exercise(
        &plan,
        || Ok(()),
        |attempts| {
            assert_eq!(attempts, plan);
            writeln!(BrokenOutput, "cleanup failed")
        },
    )?;
    let error = result
        .expect_err("unconfirmed cleanup must fail")
        .to_string();
    assert!(error.contains("recovery.txt") && error.contains("delete_code: 5, read_code: 0"));
    assert_eq!(calls, ["create", "delete", "read", "delete", "read"]);
    assert_eq!(
        record.as_deref(),
        Some(format!("target={TARGET}\ncredential_type=generic\npersist=session\n").as_str())
    );
    Ok(())
}

#[test]
fn delete_success_with_unconfirmed_absence_still_retries() -> io::Result<()> {
    let plan = [
        Attempt {
            delete_code: 0,
            read_code: ERROR_ACCESS_DENIED,
        },
        REMOVED,
    ];
    let (result, calls, record) = exercise(
        &plan,
        || Ok(()),
        |attempts| {
            assert_eq!(attempts, plan);
            Ok(())
        },
    )?;
    result?;
    assert_eq!(calls, ["create", "delete", "read", "delete", "read"]);
    assert!(record.is_none());
    Ok(())
}

#[test]
fn unwind_runs_the_cleanup_guard() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let recovery = tmp.path().join("recovery.txt");
    let calls = RefCell::new(Vec::new());
    let store = Substitute {
        calls: &calls,
        attempts: &[REMOVED],
        recovery: &recovery,
        index: 0,
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        with_credential(
            store,
            &recovery,
            TARGET,
            || panic_any("substitute unwind"),
            |_| Ok(()),
        )
    }));
    assert!(result.is_err());
    assert_eq!(calls.into_inner(), ["create", "delete", "read"]);
    assert!(!recovery.try_exists()?);
    Ok(())
}
