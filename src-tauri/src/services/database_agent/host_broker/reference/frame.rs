//! 受控 helper 与宿主可共用的纯编解码；不依赖宿主授权、凭据或审计模块。

use crate::database_agent_protocol::ConnectionRef;
use serde::{Deserialize, Serialize};

#[derive(Debug)]
pub(crate) struct InvalidFrame;

/// 两个方向都只有一个字段。不要派生 Debug 或在失败时转发解析器的原文。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReferenceFrame {
    pub(super) connection_ref: ConnectionRef,
}

impl ReferenceFrame {
    // cr_ + 规范 UUID v4；接收方必须在读取前就限制帧长。
    pub(crate) const SIZE: usize =
        br#"{"connection_ref":"cr_00000000-0000-4000-8000-000000000000"}"#.len();

    pub(crate) fn encode(&self) -> Result<Vec<u8>, InvalidFrame> {
        serde_json::to_vec(self).map_err(|_| InvalidFrame)
    }

    pub(crate) fn decode(input: &[u8]) -> Result<Self, InvalidFrame> {
        if input.len() != Self::SIZE {
            return Err(InvalidFrame);
        }
        let frame: Self = serde_json::from_slice(input).map_err(|_| InvalidFrame)?;
        // serde 支持按位置反序列化结构体；拒绝数组、别名及非规范编码。
        if frame.encode()? != input {
            return Err(InvalidFrame);
        }
        Ok(frame)
    }
}
