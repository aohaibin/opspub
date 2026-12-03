//! Windows 受限启动候选。由独立合成夹具调用，暂未接入桌面宿主。
#![cfg(windows)]

mod identity;
mod image;
#[cfg(test)]
mod tests;

use std::{
    ffi::{c_void, OsStr, OsString},
    fs::File,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{
        GetHandleInformation, SetHandleInformation, ERROR_CANCELLED, ERROR_INSUFFICIENT_BUFFER,
        HANDLE, HANDLE_FLAG_INHERIT, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::SECURITY_CAPABILITIES,
    System::{
        JobObjects::{
            CreateJobObjectW, IsProcessInJob, JobObjectBasicAccountingInformation,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
            TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Memory::{GetProcessHeap, HeapAlloc, HeapFree},
        Pipes::CreatePipe,
        SystemInformation::GetWindowsDirectoryW,
        Threading::{
            CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, GetProcessId,
            InitializeProcThreadAttributeList, QueryFullProcessImageNameW, ResumeThread,
            TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW,
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
            PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
        },
    },
};

pub use identity::Profile;
use image::{wide, Directory};

pub const HELPER_FILENAME: &str = "opspub-db-agent.exe";
const JOB_FLAGS: u32 = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
const REAP_TIMEOUT_MS: u32 = 10_000;

pub struct Child {
    process: Process,
    pub stdin: Option<File>,
    pub stdout: File,
    pub stderr: File,
}

impl Child {
    pub fn id(&self) -> u32 {
        // SAFETY: process 持有从 CreateProcessW 返回的有效句柄。
        unsafe { GetProcessId(self.process.handle.as_raw_handle()) }
    }

    pub fn wait(&mut self) -> io::Result<u32> {
        self.process.finish()
    }

    pub fn cancel(&mut self) -> io::Result<u32> {
        if let Some(job) = &self.process.job {
            // SAFETY: job 是本次启动创建并独占的句柄。
            if let Err(error) = win32(
                unsafe { TerminateJobObject(job.as_raw_handle(), ERROR_CANCELLED) },
                "TerminateJobObject",
            ) {
                return Err(with_cleanup(error, self.process.close()));
            }
        }
        self.process.finish()
    }

    pub fn close(&mut self) -> io::Result<u32> {
        self.process.close()
    }
}

/// `helper_dir` 由宿主确定并保护其写入 ACL。摘要来自受信的产物元数据。
/// `work_dir` 属于本次会话，由调用方准备 ACL 并在退出后删除。
/// 调用方需要保证创建窗口内没有其他线程以未筛选的句柄继承方式启动进程。
pub fn launch(
    profile: Profile,
    helper_dir: &Path,
    expected_sha256: [u8; 32],
    work_dir: &Path,
) -> io::Result<Child> {
    launch_checked(
        profile,
        helper_dir,
        expected_sha256,
        work_dir,
        |_, _| Ok(()),
    )
}

fn launch_checked(
    profile: Profile,
    helper_dir: &Path,
    expected_sha256: [u8; 32],
    work_dir: &Path,
    before_resume: impl FnOnce(&Process, &OwnedHandle) -> io::Result<()>,
) -> io::Result<Child> {
    let helper_dir = Directory::lock(helper_dir)?;
    let image = helper_dir.helper(expected_sha256)?;
    let work = Directory::lock(work_dir)?;
    let exe = wide(helper_dir.path.join(HELPER_FILENAME).as_os_str())?;
    let cwd = wide(work.path.as_os_str())?;
    let mut command = wide(OsStr::new(HELPER_FILENAME))?;
    let environment = environment(&work.path)?;

    let job = create_job()?;
    let job_list = [job.as_raw_handle()];
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: profile.sid(),
        ..Default::default()
    };
    let (child_stdin, host_stdin) = pipe()?;
    let (host_stdout, child_stdout) = pipe()?;
    let (host_stderr, child_stderr) = pipe()?;
    let stdio = [
        child_stdin.as_raw_handle(),
        child_stdout.as_raw_handle(),
        child_stderr.as_raw_handle(),
    ];
    for handle in [&host_stdin, &host_stdout, &host_stderr, &job] {
        verify_inherit(handle.as_raw_handle(), false)?;
    }

    let attributes = Attributes::new()?;
    attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &job_list)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &security)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &stdio)?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        startup.StartupInfo.hStdInput,
        startup.StartupInfo.hStdOutput,
        startup.StartupInfo.hStdError,
    ] = stdio;
    startup.lpAttributeList = attributes.list;

    // Win32 要求白名单中的端点可继承。将其可继承时段限制到 CreateProcessW 前后。
    for handle in stdio {
        set_inherit(handle)?;
        verify_inherit(handle, true)?;
    }
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: 映像、命令、环境和目录是 NUL 结尾的 UTF-16 缓冲区。属性引用的对象存活至调用结束。
    let created = win32(
        unsafe {
            CreateProcessW(
                exe.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_NO_WINDOW
                    | CREATE_SUSPENDED
                    | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &mut info,
            )
        },
        "CreateProcessW(AppContainer, Job, stdio)",
    );
    drop(attributes);
    drop((child_stdin, child_stdout, child_stderr));
    created?;

    // SAFETY: CreateProcessW 成功后两个真实句柄均由本进程独占。
    let mut process = Process {
        handle: unsafe { OwnedHandle::from_raw_handle(info.hProcess) },
        job: Some(job),
        profile,
    };
    let thread = unsafe { OwnedHandle::from_raw_handle(info.hThread) };
    let resume = (|| {
        process.verify_job()?;
        identity::verify(process.handle.as_raw_handle(), &process.profile)?;
        let mut loaded = vec![0; 32768];
        let mut length = loaded.len() as u32;
        // SAFETY: 目标句柄有效，长度与已分配的 UTF-16 输出空间一致。
        win32(
            unsafe {
                QueryFullProcessImageNameW(
                    process.handle.as_raw_handle(),
                    0,
                    loaded.as_mut_ptr(),
                    &mut length,
                )
            },
            "QueryFullProcessImageNameW",
        )?;
        image::verify_loaded_image(&image, &loaded[..length as usize])?;
        before_resume(&process, &host_stdout)?;
        // SAFETY: 只有核验通过后，才恢复 CreateProcessW 挂起的初始线程。
        let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
        if previous == 1 {
            Ok(())
        } else if previous == u32::MAX {
            win32(0, "ResumeThread")
        } else {
            Err(invalid("unexpected initial thread suspend count"))
        }
    })();
    if let Err(error) = resume {
        return Err(with_cleanup(error, process.abort_start()));
    }

    Ok(Child {
        stdin: Some(File::from(host_stdin)),
        stdout: File::from(host_stdout),
        stderr: File::from(host_stderr),
        process,
    })
}

struct Process {
    handle: OwnedHandle,
    job: Option<OwnedHandle>,
    profile: Profile,
}

impl Process {
    fn verify_job(&self) -> io::Result<()> {
        let job = self
            .job
            .as_ref()
            .ok_or_else(|| invalid("missing startup Job"))?;
        let mut in_job = 0;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: process 和 job 句柄由同次启动持有，输出缓冲区对应查询类型。
        win32(
            unsafe {
                IsProcessInJob(
                    self.handle.as_raw_handle(),
                    job.as_raw_handle(),
                    &mut in_job,
                )
            },
            "IsProcessInJob",
        )?;
        win32(
            unsafe {
                QueryInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    null_mut(),
                )
            },
            "QueryInformationJobObject(limits)",
        )?;
        if in_job == 0
            || limits.BasicLimitInformation.LimitFlags != JOB_FLAGS
            || limits.BasicLimitInformation.ActiveProcessLimit != 1
            || active_processes(job)? != 1
        {
            return Err(invalid("suspended process Job restrictions mismatch"));
        }
        Ok(())
    }

    fn finish(&mut self) -> io::Result<u32> {
        let code = wait_exit(&self.handle)?;
        if let Some(job) = &self.job {
            wait_empty_job(job)?;
        }
        drop(self.job.take());
        self.profile.delete()?;
        Ok(code)
    }

    fn close(&mut self) -> io::Result<u32> {
        drop(self.job.take());
        self.finish()
    }

    fn abort_start(&mut self) -> io::Result<u32> {
        // 启动核验失败时直接终止本次挂起的进程，即使 Job 成员关系本身未能核实。
        let status = win32(
            unsafe { TerminateProcess(self.handle.as_raw_handle(), ERROR_CANCELLED) },
            "TerminateProcess(suspended helper)",
        );
        match status {
            Ok(()) => self.finish(),
            Err(error) => match self.close() {
                Ok(code) => Ok(code),
                Err(cleanup) => Err(with_cleanup(error, Err(cleanup))),
            },
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // 持有的最后一个 Job 句柄关闭时，系统回收受限进程。显式关闭可以报告等待或删除失败。
        let _ = self.close();
    }
}

fn create_job() -> io::Result<OwnedHandle> {
    // SAFETY: 使用默认安全描述符并创建无名、不可继承的 Job。
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(last_error("CreateJobObjectW"));
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_FLAGS;
    // 单一活动进程限制保证私有 RPC 端点不会转交给 Job 内的另一个进程。
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    // SAFETY: job 有效，缓冲区大小与扩展限制结构一致。
    win32(
        unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        },
        "SetInformationJobObject",
    )?;
    Ok(job)
}

fn active_processes(job: &OwnedHandle) -> io::Result<u32> {
    let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // SAFETY: job 有效，缓冲区大小与基本统计结构一致。
    win32(
        unsafe {
            QueryInformationJobObject(
                job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            )
        },
        "QueryInformationJobObject(accounting)",
    )?;
    Ok(accounting.ActiveProcesses)
}

fn wait_empty_job(job: &OwnedHandle) -> io::Result<()> {
    // Windows 可以先发出进程退出信号，再更新 Job 统计。
    let deadline = Instant::now() + Duration::from_millis(REAP_TIMEOUT_MS.into());
    while active_processes(job)? != 0 {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Job still has active members",
            ));
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn wait_exit(process: &OwnedHandle) -> io::Result<u32> {
    // SAFETY: 调用方拥有具有同步和查询权限的真实进程句柄。
    match unsafe { WaitForSingleObject(process.as_raw_handle(), REAP_TIMEOUT_MS) } {
        WAIT_OBJECT_0 => {
            let mut exit = 0;
            win32(
                unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut exit) },
                "GetExitCodeProcess",
            )?;
            Ok(exit)
        }
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "waiting for helper exit",
        )),
        WAIT_FAILED => Err(last_error("WaitForSingleObject")),
        _ => Err(invalid("unexpected process wait result")),
    }
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read = null_mut();
    let mut write = null_mut();
    // SAFETY: 两个输出地址有效，默认安全属性创建不可继承的匿名管道端点。
    win32(
        unsafe { CreatePipe(&mut read, &mut write, null(), 0) },
        "CreatePipe",
    )?;
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    })
}

fn set_inherit(handle: HANDLE) -> io::Result<()> {
    // SAFETY: 仅用于本次启动调用方拥有的真实管道端点。
    win32(
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) },
        "SetHandleInformation",
    )
}

fn verify_inherit(handle: HANDLE, expected: bool) -> io::Result<()> {
    let mut flags = 0;
    // SAFETY: 句柄有效，flags 接收 DWORD 位标志。
    win32(
        unsafe { GetHandleInformation(handle, &mut flags) },
        "GetHandleInformation",
    )?;
    if (flags & HANDLE_FLAG_INHERIT != 0) != expected {
        return Err(invalid("unexpected handle inheritance flag"));
    }
    Ok(())
}

fn environment(work: &Path) -> io::Result<Vec<u16>> {
    let mut windows = vec![0; 32768];
    // SAFETY: GetWindowsDirectoryW 只写入传入的缓冲区。
    let len = unsafe { GetWindowsDirectoryW(windows.as_mut_ptr(), windows.len() as u32) } as usize;
    if len == 0 || len >= windows.len() || windows.get(1).copied() != Some(b':' as u16) {
        return Err(invalid("unexpected Windows directory"));
    }
    let root = OsString::from_wide(&windows[..len]);
    let drive = OsString::from_wide(&windows[..2]);
    let work = work.as_os_str();
    let mut block = Vec::new();
    // 参照 Windows-1，指向独立工作目录和系统目录。Windows 要求按名称排序并以双 NUL 结束。
    for (key, value) in [
        ("APPDATA", work),
        ("LOCALAPPDATA", work),
        ("SystemDrive", &drive),
        ("SystemRoot", &root),
        ("TEMP", work),
        ("TMP", work),
        ("USERPROFILE", work),
        ("WINDIR", &root),
    ] {
        block.extend(key.encode_utf16());
        block.push(b'=' as u16);
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

struct Attributes {
    heap: HANDLE,
    list: *mut c_void,
    initialized: bool,
}

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut length = 0;
        // SAFETY: 空列表用于查询三个属性所需的字节数。
        let result = unsafe { InitializeProcThreadAttributeList(null_mut(), 3, 0, &mut length) };
        if result != 0
            || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
            || length == 0
        {
            return Err(invalid("attribute list size query failed"));
        }
        let heap = unsafe { GetProcessHeap() };
        if heap.is_null() {
            return Err(last_error("GetProcessHeap"));
        }
        let list = unsafe { HeapAlloc(heap, 0, length) };
        if list.is_null() {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        let mut attributes = Self {
            heap,
            list,
            initialized: false,
        };
        // SAFETY: 系统堆分配满足结构对齐，长度来自第一次调用。
        win32(
            unsafe { InitializeProcThreadAttributeList(list, 3, 0, &mut length) },
            "InitializeProcThreadAttributeList",
        )?;
        attributes.initialized = true;
        Ok(attributes)
    }

    fn set<T>(&self, attribute: u32, value: &T) -> io::Result<()> {
        // 由 launch 保持各属性值在 CreateProcessW 和 DeleteProcThreadAttributeList 完成前有效。
        win32(
            unsafe {
                UpdateProcThreadAttribute(
                    self.list,
                    0,
                    attribute as usize,
                    (value as *const T).cast(),
                    size_of::<T>(),
                    null_mut(),
                    null(),
                )
            },
            "UpdateProcThreadAttribute",
        )
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: 列表的初始化状态和系统堆分配由此对象独占记录。
        unsafe {
            if self.initialized {
                DeleteProcThreadAttributeList(self.list);
            }
            HeapFree(self.heap, 0, self.list);
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn last_error(operation: &'static str) -> io::Error {
    let cause = io::Error::last_os_error();
    io::Error::new(cause.kind(), format!("{operation}: {cause}"))
}

fn win32(result: i32, operation: &'static str) -> io::Result<()> {
    if result == 0 {
        Err(last_error(operation))
    } else {
        Ok(())
    }
}

fn with_cleanup(error: io::Error, cleanup: io::Result<u32>) -> io::Error {
    match cleanup {
        Ok(_) => error,
        Err(cleanup) => io::Error::other(format!("{error}, cleanup: {cleanup}")),
    }
}
