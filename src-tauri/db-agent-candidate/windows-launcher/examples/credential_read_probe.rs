//! 独立的合成 Generic Credential 访问探针，只输出令牌标志和 API 状态。

#[cfg(not(windows))]
fn main() {
    eprintln!("This fixture requires Windows");
    std::process::exit(1);
}

#[cfg(windows)]
#[path = "credential_fixture/target.rs"]
mod target;

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::{
        env, io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::GetLastError,
        Security::{
            Credentials::{CredFree, CredReadW, CRED_TYPE_GENERIC},
            GetTokenInformation, TokenIsAppContainer, TOKEN_QUERY,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    if env::args_os().count() != 1 {
        return Err(io::Error::other("the probe accepts no arguments"));
    }
    let target = target::for_work_dir(&env::current_dir()?)?;
    let mut token = null_mut();
    // SAFETY: 当前进程伪句柄有效，成功后由 OwnedHandle 接管查询句柄。
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut appcontainer = 0u32;
    let mut length = 0;
    // SAFETY: TokenIsAppContainer 的输出为 DWORD，另一个指针接收实际长度。
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIsAppContainer,
            (&mut appcontainer as *mut u32).cast(),
            size_of::<u32>() as u32,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }

    let mut credential = null_mut();
    // SAFETY: 合成目标名以 NUL 结尾，成功后直接释放 API 返回的结构，不解引用。
    let code = unsafe {
        if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) == 0 {
            GetLastError()
        } else {
            CredFree(credential.cast());
            0
        }
    };
    println!("appcontainer={appcontainer} cred_read_win32={code}");
    Ok(())
}
