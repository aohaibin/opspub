//! 独立、串行运行的 36B-Windows-3B 安装态验收夹具。

#[cfg(windows)]
#[path = "credential_fixture/runner.rs"]
mod credential_fixture;

#[cfg(windows)]
#[path = "network_fixture/runner.rs"]
mod network_fixture;

#[cfg(not(windows))]
fn main() {
    eprintln!("This fixture requires Windows");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    fixture::run()
}

#[cfg(windows)]
mod fixture {
    use std::{
        env,
        fs::{self, File},
        io::{self, Read, Write},
        os::windows::{
            fs::MetadataExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
        path::{Path, PathBuf},
        process::Command,
        ptr::{null, null_mut},
        thread,
        time::{Duration, Instant},
    };

    use opspub_db_agent_windows_launcher::{launch, Child, Profile, HELPER_FILENAME};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use uuid::Uuid;
    use windows_sys::Win32::{
        Foundation::{
            SetHandleInformation, ERROR_BROKEN_PIPE, ERROR_CANCELLED, HANDLE_FLAG_INHERIT,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::Isolation::GetAppContainerFolderPath,
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
        System::{
            Com::CoTaskMemFree,
            Pipes::{CreatePipe, PeekNamedPipe},
            Threading::{
                GetCurrentProcess, OpenProcess, OpenProcessToken, WaitForSingleObject,
                CREATE_NO_WINDOW, PROCESS_SYNCHRONIZE,
            },
        },
    };

    // 来自 Windows-2 最终独立复验，不从本次安装目录生成信任摘要。
    const HELPER_SHA256: [u8; 32] = [
        0x9a, 0x63, 0xf0, 0x61, 0x01, 0x18, 0x0a, 0xbc, 0x61, 0x32, 0x49, 0x5c, 0x9e, 0xa1, 0xa7,
        0xc7, 0x92, 0x45, 0x7a, 0x10, 0x6d, 0x91, 0x89, 0xd1, 0x7c, 0x97, 0xf3, 0xc7, 0x58, 0xb1,
        0xda, 0x80,
    ];
    const PIPE_DEADLINE: Duration = Duration::from_secs(5);

    pub fn run() -> io::Result<()> {
        let args: Vec<_> = env::args().collect();
        let (id, mode) = match args.as_slice() {
            [_, id] => (id, None),
            [_, id, mode]
                if matches!(mode.as_str(), "credential-isolation" | "network-isolation") =>
            {
                (id, Some(mode.as_str()))
            }
            _ => {
                return Err(io::Error::other(
                    "expected a fixture UUID and optional mode",
                ))
            }
        };
        let id = Uuid::parse_str(id).map_err(io::Error::other)?;
        assert_not_elevated()?;
        let root = env::temp_dir().join(format!("opspub-db36b3b-{}", id.simple()));
        let app = root.join("fixture app");
        let helper = app.join(HELPER_FILENAME);
        for path in [&root, &app, &helper] {
            let metadata = fs::symlink_metadata(path)?;
            require(
                metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "unexpected fixture reparse point",
            )?;
        }
        require(
            <[u8; 32]>::from(Sha256::digest(fs::read(&helper)?)) == HELPER_SHA256,
            "installed helper SHA-256 mismatch",
        )?;
        match mode {
            Some("credential-isolation") => return super::credential_fixture::run(&root, &app),
            Some("network-isolation") => return super::network_fixture::run(&root, &app),
            _ => {}
        }

        for mode in ["normal", "cancel", "close"] {
            let profile = Profile::create()?;
            let sid = profile.sid_string()?;
            let folder = profile_folder(&sid)?;
            require(folder.try_exists()?, "profile folder missing after create")?;
            let work = tempfile::Builder::new().prefix("work-").tempdir_in(&root)?;
            let work_path = work.path().to_owned();
            let read_only = format!("*{sid}:(RX)");
            let grants = [&root, &app, &helper];
            let result = (|| {
                for path in grants {
                    acl(path, &["/grant:r", &read_only])?;
                }
                acl(&work_path, &["/grant:r", &format!("*{sid}:(OI)(CI)M")])?;
                acl(&work_path, &["/setintegritylevel", "(OI)(CI)L"])?;
                for path in grants {
                    let acl = acl(path, &[])?;
                    require(
                        acl.contains(&format!("{sid}:(RX)")),
                        "fixture read/execute ACL missing",
                    )?;
                }
                let work_acl = acl(&work_path, &[])?;
                require(
                    work_acl.contains(&format!("{sid}:(OI)(CI)(M)"))
                        && work_acl.contains("(OI)(CI)(NW)"),
                    "fixture work ACL or low integrity label missing",
                )?;
                println!("mode={mode} install_profile_acl=read_execute work_profile_acl=modify work_integrity=low");
                run_session(mode, profile, &app, &work_path)
            })();

            // 即使协商失败，也检查 profile 并回收本轮工作目录和 ACL。
            let work_cleanup = work.close();
            let grant = format!("*{sid}");
            let acl_cleanup: io::Result<Vec<_>> = grants
                .map(|path| acl(path, &["/remove:g", &grant]))
                .into_iter()
                .collect();
            require(!folder.try_exists()?, "AppContainer profile folder remains")?;
            work_cleanup?;
            require(!work_path.try_exists()?, "working directory remains")?;
            acl_cleanup?;
            println!("mode={mode} profile_folder_absent=true work_directory_absent=true");
            result?;
        }
        Ok(())
    }

    fn run_session(mode: &str, profile: Profile, app: &Path, work: &Path) -> io::Result<()> {
        let (extra_reader, extra_writer) = unrelated_pipe()?;
        let mut child = launch(profile, app, HELPER_SHA256, work)?;
        let pid = child.id();
        // SAFETY: 使用 launcher 返回的当前 PID，且仅申请等待所需的权限。
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        println!("mode={mode} pid={pid} launcher_verified_pre_resume_job_token_image=true");
        drop(extra_writer);
        expect_eof(&extra_reader)?;
        request(
            &mut child,
            "agent.negotiate",
            json!({"supportedVersions":[1]}),
            json!({"protocolVersion":1}),
        )?;
        request(
            &mut child,
            "agent.capabilities",
            json!({}),
            json!({"capabilities":[]}),
        )?;
        // SAFETY: 等待句柄仍指向本轮 helper。
        require(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_TIMEOUT,
            "helper exited before the test action",
        )?;
        println!("mode={mode} live=true unrelated_pipe_eof=true protocol=1 capabilities=0");

        let code = match mode {
            "normal" => {
                drop(child.stdin.take());
                let exit = child.wait()?;
                require(exit == 0, "normal helper exit was not zero")?;
                exit
            }
            "cancel" => {
                request(
                    &mut child,
                    "agent.cancel",
                    json!({"requestId":Uuid::new_v4().to_string()}),
                    json!({"outcome":"notPending"}),
                )?;
                require(
                    child
                        .wait()
                        .is_err_and(|error| error.kind() == io::ErrorKind::TimedOut),
                    "open stdin did not yield a bounded wait timeout",
                )?;
                println!("mode={mode} wait_timed_out=true protocol_cancel=notPending");
                let exit = child.cancel()?;
                require(exit == ERROR_CANCELLED, "unexpected Job cancellation code")?;
                exit
            }
            _ => child.close()?, // 保持父端 stdin 打开，单独观察 Job 关闭。
        };

        // SAFETY: 同一个内核进程对象在回收后必须已发出退出信号。
        require(
            unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0,
            "helper process did not signal exit",
        )?;
        expect_eof(&child.stdout)?;
        expect_eof(&child.stderr)?;
        println!("mode={mode} pid={pid} exit=0x{code:08x} exit_signaled=true stdout_eof=true stderr_eof=true");
        Ok(())
    }

    fn request(child: &mut Child, method: &str, params: Value, result: Value) -> io::Result<()> {
        let id = Uuid::new_v4().to_string();
        let mut outgoing = serde_json::to_vec(&json!({
            "jsonrpc":"2.0", "id":id, "method":method, "params":params
        }))?;
        outgoing.push(b'\n');
        // 每次只发送一个固定小帧。等待回执后再写下一帧，避免累积待写数据。
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::other("missing stdin"))?;
        stdin.write_all(&outgoing)?;
        let deadline = Instant::now() + PIPE_DEADLINE;
        let mut incoming = Vec::new();
        while Instant::now() < deadline && incoming.len() < 4096 {
            match available(&child.stdout)? {
                None => break,
                Some(0) => thread::sleep(Duration::from_millis(10)),
                Some(_) => {
                    let mut byte = [0];
                    child.stdout.read_exact(&mut byte)?;
                    incoming.push(byte[0]);
                    if byte[0] == b'\n' {
                        let reply: Value = serde_json::from_slice(&incoming)?;
                        require(
                            reply == json!({"jsonrpc":"2.0", "id":id, "result":result}),
                            format!("unexpected {method} reply: {reply}"),
                        )?;
                        println!("method={method} request_id_matched=true result={result}");
                        return Ok(());
                    }
                }
            }
        }
        Err(io::Error::other(format!("missing bounded {method} reply")))
    }

    pub(super) fn expect_eof(pipe: &File) -> io::Result<()> {
        let deadline = Instant::now() + PIPE_DEADLINE;
        while Instant::now() < deadline {
            match available(pipe)? {
                None => return Ok(()),
                Some(0) => thread::sleep(Duration::from_millis(10)),
                Some(_) => return Err(io::Error::other("unexpected bytes before EOF")),
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "missing pipe EOF"))
    }

    fn available(pipe: &File) -> io::Result<Option<u32>> {
        let mut bytes = 0;
        // SAFETY: 端点由调用者持有，Peek 仅查询可读字节数。
        if unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle(),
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

    fn unrelated_pipe() -> io::Result<(File, OwnedHandle)> {
        let mut reader = null_mut();
        let mut writer = null_mut();
        // SAFETY: 输出指针可写，成功后分别接管两个管道句柄。
        if unsafe { CreatePipe(&mut reader, &mut writer, null(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let (reader, writer) = unsafe {
            (
                File::from_raw_handle(reader),
                OwnedHandle::from_raw_handle(writer),
            )
        };
        // SAFETY: 仅在本独立进程内把合成端点标为可继承，供启动白名单检查。
        if unsafe {
            SetHandleInformation(
                writer.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((reader, writer))
    }

    fn assert_not_elevated() -> io::Result<()> {
        let mut token = null_mut();
        // SAFETY: 当前进程伪句柄有效，token 接收具有只读查询权限的句柄。
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut elevation = TOKEN_ELEVATION::default();
        let mut length = 0;
        // SAFETY: 输出缓冲区对应 TokenElevation 查询类型。
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        require(
            elevation.TokenIsElevated == 0,
            "fixture runner must not be elevated",
        )?;
        println!("runner_token_elevated=false");
        Ok(())
    }

    pub(super) fn profile_folder(sid: &str) -> io::Result<PathBuf> {
        let sid: Vec<_> = sid.encode_utf16().chain([0]).collect();
        let mut path = null_mut();
        // SAFETY: 提供以 NUL 结尾的 SID，成功后的路径由调用方释放。
        let code = unsafe { GetAppContainerFolderPath(sid.as_ptr(), &mut path) };
        require(
            code == 0 && !path.is_null(),
            format!("profile folder HRESULT 0x{code:08x}"),
        )?;
        let folder = unsafe {
            let length = (0..).take_while(|&index| *path.add(index) != 0).count();
            let value = String::from_utf16(std::slice::from_raw_parts(path, length));
            CoTaskMemFree(path.cast());
            value
        };
        Ok(PathBuf::from(folder.map_err(io::Error::other)?))
    }

    pub(super) fn acl(path: &Path, args: &[&str]) -> io::Result<String> {
        let windows =
            env::var_os("SystemRoot").ok_or_else(|| io::Error::other("missing SystemRoot"))?;
        let output = Command::new(PathBuf::from(windows).join("System32/icacls.exe"))
            .creation_flags(CREATE_NO_WINDOW)
            .arg(path)
            .args(args)
            .output()?;
        require(
            output.status.success(),
            format!("icacls failed for {path:?}: {}", output.status),
        )?;
        // 校验用到的 SID 与权限标记为 ASCII，忽略本地化账户名和状态消息。
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub(super) fn require(
        condition: bool,
        message: impl Into<Box<dyn std::error::Error + Send + Sync>>,
    ) -> io::Result<()> {
        if condition {
            Ok(())
        } else {
            Err(io::Error::other(message))
        }
    }
}
