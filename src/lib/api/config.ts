import { invoke } from "./client";
import type { AppConfig } from "@/types";
import type { ApprovalPolicy } from "@/types/config";
import type { LogoColor } from "@/lib/logo";

interface LogoSyncResult {
  desktopShortcut: "synced" | "missing" | "unsupported" | "failed";
  warnings: string[];
}

// 无法确认策略时禁止使用前端默认值代替，尤其不能把已有双人策略显示成单人。
function readPolicy(value: ApprovalPolicy): ApprovalPolicy {
  if (!value || !["single", "dual", "adaptive"].includes(value.mode)
    || typeof value.productionDoubleApproval !== "boolean"
    || typeof value.revision !== "string" || !value.revision.trim()) {
    throw new Error("Invalid approval policy response");
  }
  return value;
}

export const approvalPolicyApi = {
  get: () => invoke<ApprovalPolicy>("get_approval_policy").then(readPolicy),
  // 只提交设置意图。主窗口来源、身份和审计信息均由后端确定。
  set: ({ mode, productionDoubleApproval, revision }: ApprovalPolicy) =>
    invoke<ApprovalPolicy>("set_approval_policy", {
      input: { mode, productionDoubleApproval, revision },
    }).then(readPolicy),
};

/** 配置管理 API */
export const configApi = {
  getAll: () => invoke<AppConfig[]>("get_all_config"),
  get: (key: string) => invoke<string>("get_config", { key }),
  set: (key: string, value: string) =>
    invoke<void>("set_config", { key, value }),
  delete: (key: string) => invoke<void>("delete_config", { key }),
  saveLogoColor: (color: LogoColor) => invoke<LogoSyncResult>("save_logo_color", { color }),
};
