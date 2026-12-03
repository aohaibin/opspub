#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::{env, fs::File, process::ExitCode};

    // 夹具只读取合成标记的错误类型，不读取任何文件内容。
    let marker_absent = env::var_os("OPSPUB_DB36B3A_SYNTHETIC").is_none();
    let private_file_denied = File::open("../host-only/credential.synthetic")
        .is_err_and(|error| error.raw_os_error() == Some(5));
    println!("synthetic_env_absent={marker_absent} host_only_fixture_denied={private_file_denied}");
    if marker_absent && private_file_denied {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(not(windows))]
fn main() {}
