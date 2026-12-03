use std::{
    ffi::OsStr,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    slice,
};

use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_INSUFFICIENT_BUFFER, HANDLE},
    Security::Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
    Security::{
        Authorization::ConvertSidToStringSidW, EqualSid, FreeSid, GetTokenInformation,
        TokenAppContainerSid, TokenCapabilities, TokenIsAppContainer, TokenUser, PSID,
        TOKEN_APPCONTAINER_INFORMATION, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

use crate::{image::wide, invalid, win32};

pub struct Profile {
    name: Vec<u16>,
    sid: PSID,
    created: bool,
}

impl Profile {
    pub fn create() -> io::Result<Self> {
        let name = format!("OpsPub.Db36B3A.{}", Uuid::new_v4().simple());
        let name = wide(OsStr::new(&name))?;
        let mut profile = Self {
            name,
            sid: null_mut(),
            created: false,
        };
        // SAFETY: 名称和输出指针有效。能力为空，唯一名称碰撞时直接报错。
        let result = unsafe {
            CreateAppContainerProfile(
                profile.name.as_ptr(),
                profile.name.as_ptr(),
                profile.name.as_ptr(),
                null(),
                0,
                &mut profile.sid,
            )
        };
        hresult(result, "CreateAppContainerProfile")?;
        profile.created = true;
        if profile.sid.is_null() {
            return Err(invalid("AppContainer profile has no SID"));
        }
        Ok(profile)
    }

    pub fn sid_string(&self) -> io::Result<String> {
        let mut sid_text = null_mut();
        // SAFETY: SID 归 profile 所有，Win32 为 NUL 结尾的字符串分配内存。
        win32(
            unsafe { ConvertSidToStringSidW(self.sid, &mut sid_text) },
            "ConvertSidToStringSidW",
        )?;
        let value = unsafe {
            let len = (0..).take_while(|&i| *sid_text.add(i) != 0).count();
            let value = String::from_utf16(slice::from_raw_parts(sid_text, len));
            LocalFree(sid_text.cast());
            value
        };
        value.map_err(|_| invalid("invalid AppContainer SID string"))
    }

    pub(crate) fn sid(&self) -> PSID {
        self.sid
    }

    pub(crate) fn delete(&mut self) -> io::Result<()> {
        if self.created {
            // SAFETY: 名称仍为创建时使用的 NUL 结尾字符串。
            let result = unsafe { DeleteAppContainerProfile(self.name.as_ptr()) };
            hresult(result, "DeleteAppContainerProfile")?;
            self.created = false;
        }
        Ok(())
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = self.delete();
        if !self.sid.is_null() {
            // SAFETY: 唯一 SID 所有者释放 CreateAppContainerProfile 返回的分配。
            unsafe { FreeSid(self.sid) };
        }
    }
}

fn hresult(result: i32, operation: &'static str) -> io::Result<()> {
    if result == 0 {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{operation}: HRESULT 0x{:08x}",
        result as u32
    )))
}

pub(crate) fn verify(process: HANDLE, profile: &Profile) -> io::Result<()> {
    let host_token = open_token(unsafe { GetCurrentProcess() })?;
    let child_token = open_token(process)?;
    let host_user = token_info(&host_token, TokenUser)?;
    let user = token_info(&child_token, TokenUser)?;
    let app_container = token_info(&child_token, TokenIsAppContainer)?;
    let container_sid = token_info(&child_token, TokenAppContainerSid)?;
    let capabilities = token_info(&child_token, TokenCapabilities)?;

    // SAFETY: 缓冲区按指针对齐，API 已成功按请求的类型写入记录。
    // TokenCapabilities 的首个 DWORD 是 GroupCount，零组记录没有尾部数组元素。
    let valid = unsafe {
        let host_user = (*host_user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let child_user = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let sid = (*container_sid
            .as_ptr()
            .cast::<TOKEN_APPCONTAINER_INFORMATION>())
        .TokenAppContainer;
        *app_container.as_ptr().cast::<u32>() == 1
            && !sid.is_null()
            && EqualSid(profile.sid(), sid) != 0
            && EqualSid(host_user, child_user) != 0
            && *capabilities.as_ptr().cast::<u32>() == 0
    };
    if valid {
        Ok(())
    } else {
        Err(invalid("suspended process token mismatch"))
    }
}

fn open_token(process: HANDLE) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: process 是调用方持有的进程句柄或当前进程伪句柄。
    win32(
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) },
        "OpenProcessToken",
    )?;
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

fn token_info(token: &OwnedHandle, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<usize>> {
    let mut length = 0;
    // SAFETY: 以空缓冲区调用 GetTokenInformation，取得所需字节数。
    let result =
        unsafe { GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut length) };
    if result != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || length == 0
    {
        return Err(invalid("GetTokenInformation size query failed"));
    }
    let mut buffer = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    // SAFETY: 首次调用返回的字节数已分配，缓冲区满足令牌结构的指针对齐要求。
    win32(
        unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                class,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        },
        "GetTokenInformation",
    )?;
    Ok(buffer)
}
