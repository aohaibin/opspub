use std::{
    env, fs,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, ERROR_CANCELLED},
    Security::Isolation::GetAppContainerFolderPath,
    System::{Com::CoTaskMemFree, Pipes::PeekNamedPipe},
};

use super::*;

#[path = "stdio_bridge_tests.rs"]
mod bridge;

const MARKER: &str = "OPSPUB_DB36B3A_SYNTHETIC";
const MARKER_VALUE: &str = "synthetic-db36b3a-marker";
const HELPER_SHA256: [u8; 32] = [
    0x9a, 0x63, 0xf0, 0x61, 0x01, 0x18, 0x0a, 0xbc, 0x61, 0x32, 0x49, 0x5c, 0x9e, 0xa1, 0xa7, 0xc7,
    0x92, 0x45, 0x7a, 0x10, 0x6d, 0x91, 0x89, 0xd1, 0x7c, 0x97, 0xf3, 0xc7, 0x58, 0xb1, 0xda, 0x80,
];

struct Fixture {
    root: TempDir,
    source: PathBuf,
    app: PathBuf,
    work: PathBuf,
    marker: PathBuf,
    profile: Profile,
    profile_folder: PathBuf,
    digest: [u8; 32],
}

impl Fixture {
    fn real_helper() -> io::Result<Self> {
        let path = env::var_os("OPSPUB_DB36B3A_HELPER").ok_or_else(|| {
            invalid("OPSPUB_DB36B3A_HELPER must name the accepted Windows-2 helper")
        })?;
        Self::new(PathBuf::from(path), Some(HELPER_SHA256))
    }

    fn new(source: PathBuf, expected: Option<[u8; 32]>) -> io::Result<Self> {
        let digest = digest(&source)?;
        if expected.is_some_and(|expected| expected != digest) {
            return Err(invalid(
                "fixture source differs from accepted Windows-2 SHA-256",
            ));
        }
        let profile = Profile::create()?;
        let sid = profile.sid_string()?;
        let profile_folder = profile_folder(&sid)?;
        assert!(profile_folder.try_exists()?);
        let root = tempfile::Builder::new()
            .prefix("opspub-db36b3a-")
            .tempdir()?;
        let user = system_tool("whoami.exe")?
            .args(["/user", "/fo", "csv", "/nh"])
            .output()?;
        if !user.status.success() {
            return Err(invalid("whoami /user failed"));
        }
        let output = String::from_utf8_lossy(&user.stdout);
        let user = output
            .trim()
            .rsplit(',')
            .next()
            .unwrap_or_default()
            .trim_matches('"');
        if !user.starts_with("S-1-")
            || !user
                .chars()
                .all(|c| c == 'S' || c == '-' || c.is_ascii_digit())
        {
            return Err(invalid("unexpected user SID"));
        }
        acl(
            root.path(),
            &["/inheritance:r", "/grant:r", &format!("*{user}:(OI)(CI)F")],
        )?;
        let app = root.path().join("fixture app");
        let work = root.path().join("fixture work");
        let host = root.path().join("host-only");
        fs::create_dir(&app)?;
        fs::create_dir(&work)?;
        fs::create_dir(&host)?;
        let marker = host.join("credential.synthetic");
        fs::write(&marker, MARKER_VALUE)?;
        let helper = app.join(HELPER_FILENAME);
        fs::copy(&source, &helper)?;

        acl(root.path(), &["/grant", &format!("*{sid}:(RX)")])?;
        acl(&app, &["/grant", &format!("*{sid}:(RX)")])?;
        acl(&helper, &["/grant", &format!("*{sid}:(RX)")])?;
        acl(&work, &["/grant", &format!("*{sid}:(OI)(CI)M")])?;
        acl(&work, &["/setintegritylevel", "(OI)(CI)L"])?;

        Ok(Self {
            root,
            source,
            app,
            work,
            marker,
            profile,
            profile_folder,
            digest,
        })
    }

    fn start(self) -> io::Result<(Child, Cleanup)> {
        let (profile, app, work, cleanup) = self.parts();
        let child = launch(profile, &app, cleanup.digest, &work)?;
        println!(
            "helper_pid={} profile_folder_exists={}",
            child.id(),
            cleanup.profile_folder.try_exists()?
        );
        Ok((child, cleanup))
    }

    fn parts(self) -> (Profile, PathBuf, PathBuf, Cleanup) {
        let Self {
            root,
            source,
            app,
            work,
            marker,
            profile,
            profile_folder,
            digest,
        } = self;
        let cleanup = Cleanup {
            root,
            source,
            marker,
            profile_folder,
            digest,
        };
        (profile, app, work, cleanup)
    }
}

struct Cleanup {
    root: TempDir,
    source: PathBuf,
    marker: PathBuf,
    profile_folder: PathBuf,
    digest: [u8; 32],
}

impl Cleanup {
    fn verify(self) -> io::Result<()> {
        assert_eq!(digest(&self.source)?, self.digest, "source helper changed");
        assert_eq!(fs::read(&self.marker)?, MARKER_VALUE.as_bytes());
        let profile_removed = !self.profile_folder.try_exists()?;
        let root = self.root.path().to_owned();
        self.root.close()?;
        let fixture_removed = !root.try_exists()?;
        println!("source_unchanged=true synthetic_marker_unchanged=true profile_folder_absent={profile_removed} fixture_removed={fixture_removed}");
        assert!(profile_removed && fixture_removed);
        Ok(())
    }
}

fn digest(path: &Path) -> io::Result<[u8; 32]> {
    Ok(Sha256::digest(fs::read(path)?).into())
}

fn profile_folder(sid: &str) -> io::Result<PathBuf> {
    let sid = wide(OsStr::new(sid))?;
    let mut path = null_mut();
    // SAFETY: SID 字符串和输出指针有效，成功后调用方负责释放。
    let result = unsafe { GetAppContainerFolderPath(sid.as_ptr(), &mut path) };
    if result != 0 || path.is_null() {
        return Err(io::Error::other(format!(
            "GetAppContainerFolderPath: HRESULT 0x{:08x}",
            result as u32
        )));
    }
    let folder = unsafe {
        let length = (0..).take_while(|&index| *path.add(index) != 0).count();
        let folder = OsString::from_wide(std::slice::from_raw_parts(path, length));
        CoTaskMemFree(path.cast());
        folder
    };
    Ok(PathBuf::from(folder))
}

fn system_tool(name: &str) -> io::Result<Command> {
    let root = env::var_os("SystemRoot").ok_or_else(|| invalid("missing SystemRoot"))?;
    let mut command = Command::new(PathBuf::from(root).join("System32").join(name));
    command.creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

fn acl(path: &Path, args: &[&str]) -> io::Result<()> {
    let output = system_tool("icacls.exe")?.arg(path).args(args).output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "icacls {:?} {} {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )))
}

// PeekNamedPipe 给夹具 I/O 加独立超时。无关继承端点泄漏时，EOF 检查会超时。
fn bytes_available(file: &File) -> io::Result<Option<u32>> {
    let mut bytes = 0;
    // SAFETY: 匿名管道读端和输出 DWORD 在调用期间有效，不读取管道内容。
    if unsafe {
        PeekNamedPipe(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut bytes,
            null_mut(),
        )
    } != 0
    {
        return Ok(Some(bytes));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
        Ok(None)
    } else {
        Err(error)
    }
}

fn read_until(file: &mut File, frame: bool) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    while Instant::now() < deadline {
        match bytes_available(file)? {
            None => return Ok(output),
            Some(0) => thread::sleep(Duration::from_millis(10)),
            Some(_) => {
                let mut byte = [0];
                file.read_exact(&mut byte)?;
                output.push(byte[0]);
                if frame && byte[0] == b'\n' {
                    return Ok(output);
                }
                if output.len() >= 4096 {
                    break;
                }
            }
        }
    }
    Err(invalid("pipe frame or EOF missing within fixture bounds"))
}

fn request(child: &mut Child, id: Uuid, method: &str, params: Value) -> io::Result<Value> {
    let request = json!({"jsonrpc":"2.0", "id":id.to_string(), "method":method, "params":params});
    let pipe = child
        .stdin
        .as_mut()
        .ok_or_else(|| invalid("missing stdin"))?;
    serde_json::to_writer(&mut *pipe, &request)?;
    pipe.write_all(b"\n")?;
    let frame = read_until(&mut child.stdout, true)?;
    let response: Value = serde_json::from_slice(&frame)?;
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], id.to_string());
    Ok(response)
}

fn handshake(child: &mut Child) -> io::Result<()> {
    let response = request(
        child,
        Uuid::new_v4(),
        "agent.negotiate",
        json!({"supportedVersions":[1]}),
    )?;
    assert_eq!(response["result"], json!({"protocolVersion":1}));
    Ok(())
}

fn assert_pipes_closed(child: &mut Child) -> io::Result<()> {
    assert!(read_until(&mut child.stdout, false)?.is_empty());
    assert!(read_until(&mut child.stderr, false)?.is_empty());
    println!("stdout_eof=true stderr_eof=true");
    Ok(())
}

#[test]
fn helper_handshake_uses_exclusive_pipes_and_exits_on_stdin_eof() -> io::Result<()> {
    let fixture = Fixture::real_helper()?;
    let (extra_read, extra_write) = pipe()?;
    set_inherit(extra_write.as_raw_handle())?;
    verify_inherit(extra_write.as_raw_handle(), true)?;
    let (mut child, cleanup) = fixture.start()?;
    handshake(&mut child)?;
    drop(extra_write);
    assert!(read_until(&mut File::from(extra_read), false)?.is_empty());
    assert_eq!(
        unsafe { WaitForSingleObject(child.process.pending()?.handle.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    let response = request(&mut child, Uuid::new_v4(), "agent.capabilities", json!({}))?;
    assert_eq!(response["result"], json!({"capabilities":[]}));
    println!("handshake_version=1 rpc_capabilities=0 unrelated_inheritable_writer_excluded=true");
    drop(child.stdin.take());
    assert_eq!(child.wait()?, 0);
    assert_pipes_closed(&mut child)?;
    cleanup.verify()
}

#[test]
fn cancellation_close_and_drop_reap_the_helper() -> io::Result<()> {
    for mode in ["cancel", "close", "drop"] {
        let (mut child, cleanup) = Fixture::real_helper()?.start()?;
        handshake(&mut child)?;
        if mode == "cancel" {
            let reply = request(
                &mut child,
                Uuid::new_v4(),
                "agent.cancel",
                json!({"requestId": Uuid::new_v4().to_string()}),
            )?;
            assert_eq!(reply["result"], json!({"outcome": "notPending"}));
        }
        let process = child.process.pending()?.handle.try_clone()?;
        // 保留观察句柄，排除依赖最后一个 Job 句柄关闭才终止的假阳性。
        let job = child.process.pending()?.job.try_clone()?;
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
            WAIT_TIMEOUT
        );
        let exit = match mode {
            "cancel" => {
                let code = child.cancel()?;
                assert_eq!(code, ERROR_CANCELLED);
                assert_pipes_closed(&mut child)?;
                code
            }
            "close" => {
                let code = child.close()?;
                assert_pipes_closed(&mut child)?;
                code
            }
            _ => {
                let mut stdout = child.stdout.try_clone()?;
                let mut stderr = child.stderr.try_clone()?;
                let stdin = child.stdin.take().ok_or_else(|| invalid("missing stdin"))?;
                // 保持父端 stdin 打开，排除 EOF 导致的自然退出。
                drop(child);
                assert!(read_until(&mut stdout, false)?.is_empty());
                assert!(read_until(&mut stderr, false)?.is_empty());
                drop(stdin);
                wait_exit(&process)?
            }
        };
        assert_eq!(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
            WAIT_OBJECT_0
        );
        assert_eq!(active_processes(&job)?, 0);
        println!("mode={mode} process_exit=0x{exit:08x} stdout_eof=true stderr_eof=true");
        cleanup.verify()?;
    }
    Ok(())
}

#[test]
fn denies_untrusted_inputs_and_pre_resume_identity_failure() -> io::Result<()> {
    let (profile, app, work, cleanup) = Fixture::real_helper()?.parts();
    let result = launch(profile, &app, [0; 32], &work);
    assert_launch_error(result, "helper SHA-256 mismatch");
    cleanup.verify()?;

    let (profile, app, work, cleanup) = Fixture::real_helper()?.parts();
    fs::hard_link(app.join(HELPER_FILENAME), app.join("fixture-copy.exe"))?;
    let result = launch(profile, &app, cleanup.digest, &work);
    assert_launch_error(result, "expected a single-link helper file");
    cleanup.verify()?;

    let (profile, app, work, cleanup) = Fixture::real_helper()?.parts();
    let mut wrong_profile = Profile::create()?;
    let wrong_folder = profile_folder(&wrong_profile.sid_string()?)?;
    let mut observed = None;
    let mut output = None;
    let result = launch_checked(profile, &app, cleanup.digest, &work, |process, stdout| {
        observed = Some(process.handle.try_clone()?);
        output = Some(File::from(stdout.try_clone()?));
        identity::verify(process.handle.as_raw_handle(), &wrong_profile)
    });
    assert_launch_error(result, "suspended process token mismatch");
    let process = observed.ok_or_else(|| invalid("missing suspended process observation"))?;
    assert_eq!(
        unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
        WAIT_OBJECT_0
    );
    let code = wait_exit(&process)?;
    assert_eq!(code, ERROR_CANCELLED);
    let mut output = output.ok_or_else(|| invalid("missing suspended process stdout"))?;
    assert!(read_until(&mut output, false)?.is_empty());
    println!("pre_resume_failure_reaped=true process_exit=0x{code:08x} stdout_eof=true");
    wrong_profile.delete()?;
    assert!(!wrong_folder.try_exists()?);
    cleanup.verify()
}

fn assert_launch_error(result: io::Result<Child>, expected: &str) {
    match result {
        Ok(_) => panic!("unexpected helper launch"),
        Err(error) => assert_eq!(error.to_string(), expected),
    }
    println!("launch_refused={expected}");
}

#[test]
fn runtime_environment_and_host_only_fixture_are_isolated() -> io::Result<()> {
    assert_eq!(env::var(MARKER).as_deref(), Ok(MARKER_VALUE));
    let source = env::var_os("OPSPUB_DB36B3A_ENV_PROBE").ok_or_else(|| {
        invalid("OPSPUB_DB36B3A_ENV_PROBE must name the built environment_probe.exe")
    })?;
    let (mut child, cleanup) = Fixture::new(PathBuf::from(source), None)?.start()?;
    let output = read_until(&mut child.stdout, true)?;
    assert_eq!(
        String::from_utf8_lossy(&output).trim(),
        "synthetic_env_absent=true host_only_fixture_denied=true"
    );
    assert_eq!(child.wait()?, 0);
    assert_pipes_closed(&mut child)?;
    print!("{}", String::from_utf8_lossy(&output));
    cleanup.verify()
}

mod reclamation {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque, rc::Rc};
    use windows_sys::Win32::System::Threading::DETACHED_PROCESS;

    type Trace = Rc<RefCell<Vec<&'static str>>>;

    // 只模拟主进程、profile 和故障。Job 查询使用本次测试独占的真实 Windows 句柄。
    struct Probe {
        job: OwnedHandle,
        trace: Trace,
        failures: RefCell<VecDeque<&'static str>>,
    }

    fn probe(failures: &[&'static str]) -> io::Result<(Reaper<Probe>, Trace)> {
        let trace = Trace::default();
        let process = Probe {
            job: create_job()?,
            trace: trace.clone(),
            failures: RefCell::new(failures.iter().copied().collect()),
        };
        Ok((Reaper::new(process), trace))
    }

    impl Probe {
        fn step(&self, name: &'static str) -> io::Result<()> {
            self.trace.borrow_mut().push(name);
            let mut failures = self.failures.borrow_mut();
            if failures.front() == Some(&name) {
                failures.pop_front();
                return Err(io::Error::other(name));
            }
            Ok(())
        }
    }

    impl ReapOps for Probe {
        fn terminate_job(&self) -> io::Result<()> {
            self.step("terminate_job")?;
            terminate_job(&self.job)
        }

        fn terminate_process(&self) -> io::Result<()> {
            self.step("terminate_process")
        }

        fn wait_exit(&self) -> io::Result<u32> {
            self.step("exit")
                .map_err(|error| io::Error::new(io::ErrorKind::TimedOut, error))?;
            Ok(42)
        }

        fn wait_empty_job(&self) -> io::Result<()> {
            self.step("empty")?;
            wait_empty_job(&self.job)
        }

        fn delete_profile(&mut self) -> io::Result<()> {
            // 删除失败后也必须仍能查询同一 Job。
            assert_eq!(active_processes(&self.job)?, 0);
            self.step("profile")
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            self.trace.borrow_mut().push("release");
        }
    }

    #[test]
    fn close_retries_each_failed_step_without_releasing_early() -> io::Result<()> {
        let steps = ["terminate_job", "exit", "empty", "profile", "release"];
        for index in 0..4 {
            let (mut reaper, trace) = probe(&[steps[index]])?;
            let job = reaper.pending()?.job.as_raw_handle();
            assert_eq!(
                reaper.close().expect_err("injected failure").to_string(),
                steps[index]
            );
            assert_eq!(*trace.borrow(), steps[..=index]);
            assert_eq!(reaper.pending()?.job.as_raw_handle(), job);
            trace.borrow_mut().clear();
            assert_eq!(reaper.close()?, 42);
            assert!(reaper.process.is_none());
            assert_eq!(reaper.cancel()?, 42);
            assert_eq!(reaper.finish()?, 42);
            drop(reaper);
            assert_eq!(*trace.borrow(), steps[index..]);
        }
        Ok(())
    }

    #[test]
    fn occupied_job_blocks_cleanup_after_reported_exit() -> io::Result<()> {
        let (mut reaper, trace) = probe(&[])?;
        // 用本测试映像创建一个从未恢复的挂起进程，创建时即加入 Job，避免夹具自行退出。
        let job = &reaper.pending()?.job;
        let exe = wide(env::current_exe()?.as_os_str())?;
        let jobs = [job.as_raw_handle()];
        let attributes = Attributes::new()?;
        attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = attributes.list;
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: 映像和属性列表在调用期间有效，不继承句柄，也不执行子进程代码。
        win32(
            unsafe {
                CreateProcessW(
                    exe.as_ptr(),
                    null_mut(),
                    null(),
                    null(),
                    0,
                    CREATE_SUSPENDED | DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT,
                    null(),
                    null(),
                    &startup.StartupInfo,
                    &mut info,
                )
            },
            "CreateProcessW(test member)",
        )?;
        drop(attributes);
        // SAFETY: 仅接管本次创建成功的两个句柄。
        let member = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
        drop(unsafe { OwnedHandle::from_raw_handle(info.hThread) });
        assert_eq!(active_processes(job)?, 1);

        // 模拟已观察到主进程退出，但系统仍报告一个活动成员。走真实的有界等待。
        let error = reaper.finish().expect_err("Job still occupied");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(*trace.borrow(), ["exit", "empty"]);
        assert_eq!(active_processes(&reaper.pending()?.job)?, 1);
        // 保持另一个 Job 句柄，确认 close 主动终止了成员并等到了空 Job。
        let observer = reaper.pending()?.job.try_clone()?;
        assert_eq!(reaper.close()?, 42);
        assert_eq!(active_processes(&observer)?, 0);
        assert_eq!(wait_exit(&member)?, ERROR_CANCELLED);
        assert_eq!(
            *trace.borrow(),
            [
                "exit",
                "empty",
                "terminate_job",
                "empty",
                "profile",
                "release"
            ]
        );
        Ok(())
    }

    #[test]
    fn natural_exit_needs_no_termination_and_timeout_allows_cancel() -> io::Result<()> {
        let (mut reaper, trace) = probe(&[])?;
        assert_eq!(reaper.finish()?, 42);
        assert_eq!(reaper.close()?, 42);
        assert_eq!(*trace.borrow(), ["exit", "empty", "profile", "release"]);

        let (mut reaper, trace) = probe(&["exit"])?;
        assert!(reaper.finish().is_err());
        assert_eq!(reaper.cancel()?, 42);
        assert_eq!(
            *trace.borrow(),
            [
                "exit",
                "terminate_job",
                "exit",
                "empty",
                "profile",
                "release"
            ]
        );
        Ok(())
    }

    #[test]
    fn cancel_fallback_preserves_error_and_confirms_full_cleanup() -> io::Result<()> {
        let (mut reaper, trace) = probe(&["terminate_job"])?;
        let error = reaper.cancel().expect_err("original cancellation failure");
        assert_eq!(error.to_string(), "terminate_job");
        assert_eq!(
            *trace.borrow(),
            [
                "terminate_job",
                "terminate_process",
                "exit",
                "empty",
                "profile",
                "release"
            ]
        );
        assert_eq!(reaper.close()?, 42);
        Ok(())
    }

    #[test]
    fn cancel_fallback_cannot_skip_failed_job_confirmation() -> io::Result<()> {
        let (mut reaper, trace) = probe(&["terminate_job", "empty"])?;
        let error = reaper.cancel().expect_err("unconfirmed Job");
        assert_eq!(error.to_string(), "terminate_job, cleanup: empty");
        assert_eq!(
            *trace.borrow(),
            ["terminate_job", "terminate_process", "exit", "empty"]
        );
        trace.borrow_mut().clear();
        assert_eq!(reaper.cancel()?, 42);
        assert_eq!(*trace.borrow(), ["empty", "profile", "release"]);
        Ok(())
    }

    #[test]
    fn both_termination_attempts_can_fail_before_retry() -> io::Result<()> {
        let (mut reaper, trace) = probe(&["terminate_job", "terminate_process"])?;
        let error = reaper.cancel().expect_err("both terminations failed");
        assert_eq!(
            error.to_string(),
            "terminate_job, cleanup: terminate_process"
        );
        assert_eq!(*trace.borrow(), ["terminate_job", "terminate_process"]);
        trace.borrow_mut().clear();
        assert_eq!(reaper.close()?, 42);
        assert_eq!(
            *trace.borrow(),
            ["terminate_job", "exit", "empty", "profile", "release"]
        );
        Ok(())
    }

    #[test]
    fn startup_abort_fallback_and_drop_resume_cleanup() -> io::Result<()> {
        let (mut reaper, trace) = probe(&["terminate_process", "profile"])?;
        assert!(reaper.abort_start().is_err());
        assert_eq!(
            *trace.borrow(),
            [
                "terminate_process",
                "terminate_job",
                "exit",
                "empty",
                "profile"
            ]
        );
        trace.borrow_mut().clear();
        drop(reaper);
        assert_eq!(*trace.borrow(), ["profile", "release"]);
        Ok(())
    }
}
