//! 合成夹具，仅回交规范不透明引用，不访问凭据、网络或数据库。

#[path = "../src/reference_frame.rs"]
mod reference_frame;

use reference_frame::ReferenceFrame;
use std::{
    fs,
    io::{self, Read, Write},
    thread,
    time::Duration,
};

fn main() -> io::Result<()> {
    fs::write("helper.pid", std::process::id().to_string())?;
    let mode = fs::read_to_string("mode")?;
    if mode == "stall-read" {
        loop {
            thread::sleep(Duration::from_millis(50));
        }
    }
    // 同时测试 stderr 回压不能阻止引用回交，也不能将诊断字节转发给宿主。
    if mode == "stderr" {
        let bytes = [b's'; 8192];
        for _ in 0..128 {
            io::stderr().write_all(&bytes)?;
        }
    }
    let mut input = Vec::new();
    io::stdin()
        .take((ReferenceFrame::SIZE + 2) as u64)
        .read_to_end(&mut input)?;
    if input.len() != ReferenceFrame::SIZE + 1 || input.last() != Some(&b'\n') {
        return Err(io::Error::other("invalid synthetic input"));
    }
    let frame = ReferenceFrame::decode(&input[..ReferenceFrame::SIZE])?;
    if mode == "stall-response" {
        loop {
            thread::sleep(Duration::from_millis(50));
        }
    }
    let mut output = io::stdout().lock();
    match mode.as_str() {
        "extra-field" => {
            output.write_all(&input[..ReferenceFrame::SIZE - 1])?;
            output.write_all(b",\"id\":1}\n")?;
        }
        "oversize" => {
            output.write_all(&[b'x'; 8192])?;
        }
        "tail" => {
            output.write_all(&input)?;
            output.write_all(b"x")?;
        }
        "second-frame" => {
            output.write_all(&input)?;
            output.write_all(&input)?;
        }
        "truncated" => {
            output.write_all(&input[..16])?;
        }
        "different-ref" => {
            output.write_all(br#"{"connection_ref":"cr_ffffffff-ffff-4fff-8fff-ffffffffffff"}"#)?;
            output.write_all(b"\n")?;
        }
        "hold-output" => {
            output.write_all(&input)?;
            output.flush()?;
            loop {
                thread::sleep(Duration::from_millis(50));
            }
        }
        "echo" | "stderr" => {
            output.write_all(&frame.encode())?;
            output.write_all(b"\n")?;
        }
        _ => return Err(io::Error::other("unknown synthetic mode")),
    }
    output.flush()
}
