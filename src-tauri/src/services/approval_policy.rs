//! 仅对已有审批要求加严。操作能否申请以及是否需要审批仍由原有策略决定。
use serde::de::value::{Error as DecodeError, StrDeserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::database::Database;
use crate::error::AppError;
use crate::models::{ActionRiskLevel, Server};

pub(crate) mod settings;
pub(crate) use crate::database::approval_policy::{
    APPROVAL_MODE_KEY, APPROVAL_REVISION_KEY, GATE_POLICY_KEY,
};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalRequirement {
    Denied,
    NotRequired,
    Single,
    Dual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Environment {
    Production,
    NonProduction,
    Unknown,
}

impl Environment {
    pub(crate) fn from_server(server: &Server) -> Self {
        // 沿用旧生产标记，混合标记优先按生产处理。缺少生产标记不能证明是测试环境。
        let marker =
            format!("{} {} {}", server.alias, server.group, server.tags).to_ascii_lowercase();
        if marker.contains("prod") || marker.contains("生产") {
            Self::Production
        } else if marker.split(|c: char| !c.is_alphanumeric()).any(|s| {
            matches!(
                s,
                "dev"
                    | "development"
                    | "test"
                    | "testing"
                    | "qa"
                    | "staging"
                    | "sandbox"
                    | "开发"
                    | "开发环境"
                    | "测试"
                    | "测试环境"
                    | "预发"
                    | "预发布"
            )
        }) {
            Self::NonProduction
        } else {
            Self::Unknown
        }
    }
}

impl ApprovalPolicy {
    pub(crate) fn read(db: &Database) -> Result<Self, AppError> {
        let (mode, gate) = db.read_approval_config(APPROVAL_MODE_KEY, GATE_POLICY_KEY)?;
        Self::decode(mode.as_deref(), &GatePolicy::parse(gate.as_deref())?)
    }

    fn decode(mode: Option<&str>, gate: &GatePolicy) -> Result<Self, AppError> {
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

    pub(crate) fn resolve(
        &self,
        minimum: ApprovalRequirement,
        environment: Environment,
        risk: &ActionRiskLevel,
        is_batch: bool,
    ) -> ApprovalRequirement {
        use ApprovalRequirement::*;
        if *risk == ActionRiskLevel::Extreme {
            return Denied;
        }
        if matches!(minimum, Denied | NotRequired | Dual) {
            return minimum;
        }
        // 生产高风险或批量操作的双人底线不随模式、旧偏好降低。
        let production = environment == Environment::Production;
        let production_floor = production
            && (self.production_double_approval
                || is_batch
                || matches!(risk, ActionRiskLevel::High | ActionRiskLevel::Unknown));
        let uncertain = environment == Environment::Unknown || *risk == ActionRiskLevel::Unknown;
        if production_floor
            || self.mode == ApprovalMode::Dual
            || (self.mode == ApprovalMode::Adaptive && uncertain)
        {
            Dual
        } else {
            Single
        }
    }
}

// 旧对象中的其他字段由安全页维护。显式声明审批字段还能拒绝重复键。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GatePolicy {
    #[serde(
        default,
        deserialize_with = "explicit_bool",
        skip_serializing_if = "Option::is_none"
    )]
    production_double_approval: Option<bool>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

fn explicit_bool<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(input).map(Some)
}

impl GatePolicy {
    fn parse(value: Option<&str>) -> Result<Self, AppError> {
        serde_json::from_str(value.unwrap_or("{}"))
            .map_err(|_| AppError::InvalidInput("安全闸门配置无效，无法确认生产审批偏好".into()))
    }

    fn production_preference(&self) -> bool {
        // 与安全页一致，仅在字段缺失时采用默认值，显式 null 会被拒绝。
        self.production_double_approval.unwrap_or(true)
    }
}

pub(super) fn update_other_gate_fields(db: &Database, value: &str) -> Result<(), AppError> {
    let changes = GatePolicy::parse(Some(value))?;
    db.update_gate_config(GATE_POLICY_KEY, |old| {
        let mut gate = GatePolicy::parse(old)?;
        if changes
            .production_double_approval
            .is_some_and(|value| value != gate.production_preference())
        {
            return Err(AppError::InvalidInput(
                "生产双人审批须通过专用接口修改".into(),
            ));
        }
        gate.other.extend(changes.other);
        Ok(serde_json::to_string(&gate)?)
    })
}

#[cfg(test)]
mod tests;
