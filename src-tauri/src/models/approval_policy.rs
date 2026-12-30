//! 设置读写与整库恢复共用同一份严格解析，避免把损坏的值当作缺省。
use serde::de::value::{Error as DecodeError, StrDeserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::error::AppError;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ApprovalMode {
    #[default]
    Single,
    Dual,
    Adaptive,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApprovalPolicy {
    pub(crate) mode: ApprovalMode,
    pub(crate) production_double_approval: bool,
}

impl ApprovalPolicy {
    pub(crate) fn decode(mode: Option<&str>, gate: &GatePolicy) -> Result<Self, AppError> {
        let mode = match mode {
            None => ApprovalMode::default(),
            Some(value) => ApprovalMode::deserialize(StrDeserializer::<DecodeError>::new(value))
                .map_err(|_| AppError::InvalidInput("审批模式无效，已阻止审批".into()))?,
        };
        Ok(Self {
            mode,
            production_double_approval: gate.production_preference(),
        })
    }
}

pub(crate) fn valid_revision(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|v| v.to_string() == value)
}

// 旧对象中的其他字段由安全页维护。显式声明审批字段还能拒绝重复键。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GatePolicy {
    #[serde(
        default,
        deserialize_with = "explicit_bool",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) production_double_approval: Option<bool>,
    #[serde(flatten)]
    pub(crate) other: Map<String, Value>,
}

fn explicit_bool<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(input).map(Some)
}

impl GatePolicy {
    pub(crate) fn parse(value: Option<&str>) -> Result<Self, AppError> {
        serde_json::from_str(value.unwrap_or("{}"))
            .map_err(|_| AppError::InvalidInput("安全闸门配置无效，无法确认生产审批偏好".into()))
    }

    pub(crate) fn production_preference(&self) -> bool {
        // 与安全页一致，仅在字段缺失时采用默认值，显式 null 会被拒绝。
        self.production_double_approval.unwrap_or(true)
    }
}
