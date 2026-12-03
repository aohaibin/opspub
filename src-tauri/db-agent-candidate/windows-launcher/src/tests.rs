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
        unsafe { WaitForSingleObject(child.process.handle.as_raw_handle(), 0) },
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
        let process = child.process.handle.try_clone()?;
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
                // 保持父端 stdin 打开，验证 Drop 回收来自 Job 关闭。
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
