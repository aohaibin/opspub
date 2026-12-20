//! 不透明引用的固定帧。协议只有一个规范字段，不允许通用 JSON 或错误原文透传。

use std::io;

const PREFIX: &[u8] = br#"{"connection_ref":"cr_"#;
const SUFFIX: &[u8] = br#""}"#;

/// 不实现 Debug，防止引用被诊断日志意外记录。长度校验先于任何字段解析。
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReferenceFrame([u8; Self::SIZE]);

impl ReferenceFrame {
    pub const SIZE: usize = PREFIX.len() + 36 + SUFFIX.len();

    pub fn decode(input: &[u8]) -> io::Result<Self> {
        if input.len() != Self::SIZE || !input.starts_with(PREFIX) || !input.ends_with(SUFFIX) {
            return Err(invalid_frame());
        }
        let uuid = &input[PREFIX.len()..PREFIX.len() + 36];
        for (index, &byte) in uuid.iter().enumerate() {
            let valid = match index {
                8 | 13 | 18 | 23 => byte == b'-',
                14 => byte == b'4',
                19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
                _ => byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'),
            };
            if !valid {
                return Err(invalid_frame());
            }
        }
        let mut bytes = [0; Self::SIZE];
        bytes.copy_from_slice(input);
        Ok(Self(bytes))
    }

    pub fn encode(self) -> [u8; Self::SIZE] {
        self.0
    }
}

fn invalid_frame() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Agent reference frame")
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &[u8] = br#"{"connection_ref":"cr_00000000-0000-4000-8000-000000000000"}"#;

    #[test]
    fn accepts_only_the_canonical_v4_reference() {
        assert_eq!(ReferenceFrame::SIZE, VALID.len());
        assert_eq!(ReferenceFrame::decode(VALID).unwrap().encode(), VALID);
        for input in [
            br#"{"connection_ref":"cr_00000000-0000-4000-8000-000000000000","id":1}"#.as_slice(),
            br#"["cr_00000000-0000-4000-8000-000000000000"]"#.as_slice(),
            br#"{"connection_ref": "cr_00000000-0000-4000-8000-000000000000"}"#.as_slice(),
            br#"{"connection_ref":"cr_00000000-0000-1000-8000-000000000000"}"#.as_slice(),
            br#"{"connection_ref":"cr_00000000-0000-4000-c000-000000000000"}"#.as_slice(),
            br#"{"connection_ref":"cr_00000000-0000-4000-8000-00000000000A"}"#.as_slice(),
            br#"{"connection_ref":"cr_00000000-0000-4000-8000-00000000000/"}"#.as_slice(),
        ] {
            assert!(ReferenceFrame::decode(input).is_err());
        }
        for length in 0..VALID.len() {
            assert!(ReferenceFrame::decode(&VALID[..length]).is_err());
        }
        assert!(ReferenceFrame::decode(&vec![b'x'; 1_000_000]).is_err());
    }
}
