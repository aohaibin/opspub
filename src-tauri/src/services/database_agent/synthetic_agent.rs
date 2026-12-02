//! 仅由 tests.rs 编译运行的本地子进程。无需外部运行时或数据库。

use std::{
    env, fs,
    io::{self, BufRead, Write},
    path::Path,
    process, thread,
    time::Duration,
};

// 测试对端只读取由宿主序列化的标准字段，生产代码负责完整的 JSON 校验。
fn field<'a>(frame: &'a str, name: &str) -> &'a str {
    frame
        .split_once(&format!("\"{name}\":\""))
        .and_then(|(_, tail)| tail.split_once('"'))
        .expect("synthetic request field")
        .0
}

fn success(id: &str, result: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":"{id}","result":{result}}}"#)
}

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().expect("fixture mode");
    let mode = mode.to_str().expect("UTF-8 fixture mode");
    let marker = args.next().expect("fixture marker");
    let cwd = env::current_dir()?;
    assert_eq!(Path::new(&env::var_os("TMP").expect("TMP")), cwd);
    assert_eq!(Path::new(&env::var_os("TEMP").expect("TEMP")), cwd);
    assert_eq!(Path::new(&env::var_os("TMPDIR").expect("TMPDIR")), cwd);
    assert!(env::var_os("OPSPUB_DB35_TEST_PARENT").is_none());
    fs::write(marker, cwd.to_string_lossy().as_bytes())?;
    let mut work_file = fs::OpenOptions::new();
    work_file.write(true).create_new(true);
    #[cfg(windows)]
    if mode == "hold-workspace-file" {
        use std::os::windows::fs::OpenOptionsExt;
        work_file.share_mode(0);
    }
    let _open_work_file = work_file.open("synthetic-work")?;
    if mode == "idle-crash" {
        thread::spawn(|| loop {
            if Path::new("exit-now").is_file() {
                process::exit(73);
            }
            thread::sleep(Duration::from_millis(10));
        });
    }
    eprintln!("fixture stderr DB35_SECRET_STDERR");
    let mut delayed = None;
    let mut stdout = io::stdout().lock();
    for frame in io::stdin().lock().lines() {
        let frame = frame?;
        let id = field(&frame, "id");
        let method = field(&frame, "method");
        let response = match method {
            "agent.negotiate" => match mode {
                "handshake-timeout" => continue,
                "version" => success(id, r#"{"protocolVersion":99}"#),
                "wrong-id" => success(
                    "ae9b216a-fd2a-46f8-a326-bbe5a0351043",
                    r#"{"protocolVersion":1}"#,
                ),
                "oversize" => {
                    stdout.write_all(&vec![b'x'; 1024 * 1024 + 1])?;
                    stdout.flush()?;
                    continue;
                }
                _ => success(id, r#"{"protocolVersion":1}"#),
            },
            "agent.capabilities" if mode == "undecodable" => "DB35_SECRET_STDOUT".to_string(),
            "agent.capabilities" => success(
                id,
                r#"{"capabilities":["testConnection","listNamespaces"]}"#,
            ),
            "db.testConnection" | "db.listNamespaces" => {
                let result = if method == "db.testConnection" {
                    r#"{"latencyMs":7}"#
                } else {
                    r#"{"items":["synthetic_namespace"],"nextCursor":null}"#
                };
                match mode {
                    "crash" => process::exit(71),
                    "wrong-request" => success("ae9b216a-fd2a-46f8-a326-bbe5a0351043", result),
                    "error" => format!(
                        r#"{{"jsonrpc":"2.0","id":"{id}","error":{{"code":-32010,"message":"DB35_SECRET_PEER_ERROR"}}}}"#
                    ),
                    _ if delayed.is_none()
                        && !Path::new("sent-cancel").exists()
                        && matches!(mode, "late-first" | "ack-first" | "cancelled" | "ignore") =>
                    {
                        let mut late = success(id, result);
                        if mode == "late-first" {
                            // 让宿主在请求截止时仍缓存着一段不完整的响应。
                            stdout.write_all(&late.as_bytes()[..10])?;
                            stdout.flush()?;
                            late = late.split_off(10);
                        }
                        if mode == "cancelled" {
                            late = format!(
                                r#"{{"jsonrpc":"2.0","id":"{id}","error":{{"code":-32007,"message":"DB35_SECRET_CANCEL"}}}}"#
                            );
                        }
                        delayed = Some((id.to_owned(), late));
                        fs::write("request-active", b"")?;
                        continue;
                    }
                    _ => success(id, result),
                }
            }
            "agent.cancel" => {
                let (target, late) = delayed.take().expect("one active request");
                assert_eq!(field(&frame, "requestId"), target);
                assert_ne!(id, target);
                fs::write("sent-cancel", b"")?;
                let ack = success(
                    id,
                    if mode == "late-first" {
                        r#"{"outcome":"notPending"}"#
                    } else {
                        r#"{"outcome":"requested"}"#
                    },
                );
                match mode {
                    "ignore" => continue,
                    "late-first" => {
                        writeln!(stdout, "{late}")?;
                        ack
                    }
                    _ => {
                        writeln!(stdout, "{ack}")?;
                        late
                    }
                }
            }
            _ => process::exit(72),
        };
        write!(stdout, "{response}\r\n")?;
        stdout.flush()?;
    }
    Ok(())
}
