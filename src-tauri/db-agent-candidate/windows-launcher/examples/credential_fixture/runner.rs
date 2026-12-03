use std::{
    env, fs,
    io::{self, Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    ptr::null_mut,
};

use opspub_db_agent_windows_launcher::{launch, Profile, HELPER_FILENAME};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_NOT_FOUND, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_SESSION,
        CRED_TYPE_GENERIC,
    },
    System::Threading::{WaitForSingleObject, CREATE_NO_WINDOW},
};

use super::fixture::{acl, expect_eof, profile_folder, require};

#[path = "cleanup.rs"]
mod cleanup;
#[path = "target.rs"]
mod target;

pub(super) fn run(root: &Path, app: &Path) -> io::Result<()> {
    let id = Uuid::new_v4().simple().to_string();
    let work = root.join(format!("{}{id}", target::PREFIX));
    let probe_dir = app.join(format!("credential-probe-{id}"));
    let image = probe_dir.join(HELPER_FILENAME);
    let source = env::current_exe()?.with_file_name("credential_read_probe.exe");
    let recovery = source.with_file_name(format!("{}{id}.recovery.txt", target::PREFIX));
    let digest: [u8; 32] = Sha256::digest(fs::read(&source)?).into();
    fs::create_dir(&probe_dir)?;
    let outcome = (|| {
        fs::copy(&source, &image)?;
        require(
            <[u8; 32]>::from(Sha256::digest(fs::read(&image)?)) == digest,
            "staged probe digest mismatch",
        )?;
        let digest_text: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        writeln!(
            io::stdout().lock(),
            "credential_probe_image={} sha256={digest_text}",
            image.display()
        )?;
        fs::create_dir(&work)?;
        let outcome = run_with_work(root, app, &probe_dir, &image, &work, digest, &recovery);
        let work_cleanup = fs::remove_dir(&work)
            .and_then(|()| require(!work.try_exists()?, "credential work directory remains"))
            .and_then(|()| writeln!(io::stdout().lock(), "credential_work_directory_absent=true"));
        outcome.and(work_cleanup)
    })();
    match fs::remove_file(&image) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    fs::remove_dir(&probe_dir)?;
    require(
        !probe_dir.try_exists()?,
        "credential probe directory remains",
    )?;
    let logged = writeln!(
        io::stdout().lock(),
        "credential_probe_directory_absent=true"
    );
    outcome.and(logged)
}

fn run_with_work(
    root: &Path,
    app: &Path,
    probe_dir: &Path,
    image: &Path,
    work: &Path,
    digest: [u8; 32],
    recovery: &Path,
) -> io::Result<()> {
    let target = target::for_work_dir(work)?;
    let target_name = String::from_utf16_lossy(&target[..target.len() - 1]);
    require(
        ordinary("before_create", image, work)? == ERROR_NOT_FOUND,
        "fresh target absence could not be confirmed",
    )?;

    cleanup::with_credential(
        SyntheticCredential(&target),
        recovery,
        &target_name,
        || {
            writeln!(
                io::stdout().lock(),
                "credential_write_win32=0 persist=session blob_bytes=0"
            )?;
            require(
                ordinary("positive", image, work)? == 0,
                "ordinary positive control failed",
            )?;
            let observation =
                restricted(probe_dir, work, digest, [root, app, probe_dir, image, work]);
            let still_present = ordinary("still_present", image, work)
                .and_then(|code| require(code == 0, "credential vanished during comparison"));
            let code = observation?;
            still_present?;
            require(
                code == ERROR_ACCESS_DENIED,
                format!("restricted CredReadW returned {code}; explicit denial not established"),
            )
        },
        |attempts| {
            let mut output = io::stdout().lock();
            for (index, attempt) in attempts.iter().enumerate() {
                writeln!(output, "credential_cleanup_attempt={} credential_delete_win32={} credential_readback_win32={}",
                    index + 1, attempt.delete_code, attempt.read_code)?;
            }
            Ok(())
        },
    )
}

struct SyntheticCredential<'a>(&'a [u16]);

impl cleanup::Store for SyntheticCredential<'_> {
    fn create(&mut self) -> io::Result<()> {
        // 空 blob 让本轮验证 Win32 对条目的访问判定，系统和探针均无需处理秘密值。
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: self.0.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_SESSION,
            ..Default::default()
        };
        // SAFETY: 结构体存活至调用返回，唯一非空指针指向 NUL 结尾的本轮合成目标。
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn delete(&mut self) -> u32 {
        // SAFETY: 精确目标以 NUL 结尾，且仅由已接管清理责任的守卫调用。
        unsafe {
            if CredDeleteW(self.0.as_ptr(), CRED_TYPE_GENERIC, 0) == 0 {
                GetLastError()
            } else {
                0
            }
        }
    }

    fn read(&mut self) -> u32 {
        let mut credential = null_mut();
        // SAFETY: 复读沿用同一 NUL 结尾的合成目标，API 返回结构在成功后直接释放。
        unsafe {
            if CredReadW(self.0.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) == 0 {
                GetLastError()
            } else {
                CredFree(credential.cast());
                0
            }
        }
    }
}

fn ordinary(phase: &str, image: &Path, work: &Path) -> io::Result<u32> {
    let mut child = Command::new(image)
        .creation_flags(CREATE_NO_WINDOW)
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    // SAFETY: 进程由此函数创建，等待句柄在子进程对象释放前有效。
    match unsafe { WaitForSingleObject(child.as_raw_handle(), 10_000) } {
        WAIT_OBJECT_0 => (),
        result => {
            let error = if result == WAIT_TIMEOUT {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "ordinary credential probe timed out",
                )
            } else {
                io::Error::last_os_error()
            };
            let _ = child.kill();
            child.wait()?;
            return Err(error);
        }
    }
    let output = child.wait_with_output()?;
    writeln!(
        io::stdout().lock(),
        "phase={phase} pid={pid} process_exit={}",
        output.status.code().unwrap_or(-1)
    )?;
    require(
        output.status.success() && output.stderr.is_empty(),
        "ordinary probe failed or wrote stderr",
    )?;
    record_read(phase, 0, &output.stdout)
}

fn restricted(
    probe_dir: &Path,
    work: &Path,
    digest: [u8; 32],
    grants: [&Path; 5],
) -> io::Result<u32> {
    let profile = Profile::create()?;
    let sid = profile.sid_string()?;
    let folder = profile_folder(&sid)?;
    require(
        folder.try_exists()?,
        "credential probe profile folder missing",
    )?;
    let grant = format!("*{sid}");
    let read_execute = format!("{grant}:(RX)");
    let observation = (|| {
        for path in grants {
            acl(path, &["/grant:r", &read_execute])?;
            require(
                acl(path, &[])?.contains(&format!("{sid}:(RX)")),
                "credential probe RX ACL missing",
            )?;
        }
        let mut child = launch(profile, probe_dir, digest, work)?;
        let pid = child.id();
        writeln!(io::stdout().lock(), "phase=restricted pid={pid} launcher_verified_pre_resume_job_token_image=true profile_acl=read_execute")?;
        drop(child.stdin.take());
        let code = match child.wait() {
            Ok(code) => code,
            Err(error) => {
                let cancelled = child.cancel()?;
                return Err(io::Error::other(format!(
                    "restricted wait failed: {error}, cancelled exit={cancelled}"
                )));
            }
        };
        writeln!(
            io::stdout().lock(),
            "phase=restricted pid={pid} process_exit={code}"
        )?;
        require(code == 0, "restricted probe process failed")?;
        let mut output = Vec::new();
        (&mut child.stdout).take(129).read_to_end(&mut output)?;
        require(output.len() < 129, "restricted probe output exceeds limit")?;
        expect_eof(&child.stdout)?;
        expect_eof(&child.stderr)?;
        record_read("restricted", 1, &output)
    })();

    // 同一次 profile 的 SID 只出现在这些精确路径上，尽量执行全部 ACL 回收。
    let cleanup = grants.map(|path| acl(path, &["/remove:g", &grant]));
    require(
        !folder.try_exists()?,
        "credential probe AppContainer profile folder remains",
    )?;
    for result in cleanup {
        result?;
    }
    for path in grants {
        require(
            !acl(path, &[])?.contains(&sid),
            "credential probe ACL remains",
        )?;
    }
    let logged = writeln!(
        io::stdout().lock(),
        "credential_probe_profile_folder_absent=true credential_probe_acl_removed=true"
    );
    observation.and_then(|code| logged.map(|()| code))
}

fn record_read(phase: &str, appcontainer: u32, output: &[u8]) -> io::Result<u32> {
    // 只记录预期令牌标志和数字错误码，异常输出也不会进入日志。
    let output = std::str::from_utf8(output).ok();
    let prefix = format!("appcontainer={appcontainer} cred_read_win32=");
    let code = output
        .and_then(|output| output.strip_prefix(&prefix))
        .and_then(|code| code.trim_end_matches(['\r', '\n']).parse::<u32>().ok())
        .ok_or_else(|| io::Error::other("credential probe status or token was unexpected"))?;
    writeln!(
        io::stdout().lock(),
        "phase={phase} appcontainer={appcontainer} cred_read_win32={code}"
    )?;
    Ok(code)
}
