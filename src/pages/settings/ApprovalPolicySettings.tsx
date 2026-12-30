import { useEffect } from "react";
import { Alert, Button, Radio, Spin, Switch } from "antd";
import type { CommandError } from "@/lib/api/client";
import { useApprovalPolicyStore } from "@/store/approval-policy";
import { useSettingsStore } from "@/store/settings";
import { translateSettings } from "@/pages/settings/translations";

const modes = [
  ["single", "单人（默认）", "通常由一人审批，强制双人规则仍然有效。"],
  ["dual", "双人", "所有需要审批的操作都需两名不同的审批人。"],
  ["adaptive", "智能分级", "环境或风险等级未知时，自动升级为双人审批。"],
] as const;

// 专用命令返回固定的中文提示。英文界面按错误码翻译，不显示未知 IPC 异常原文。
const englishErrors: Record<string, string> = {
  APPROVAL_SOURCE_DENIED: "Use the main OpsPub window on this device.",
  APPROVAL_POLICY_INVALID: "Invalid approval settings.",
  APPROVAL_POLICY_DAMAGED: "Check the existing approval settings on this device.",
  APPROVAL_POLICY_CONFLICT: "The policy changed elsewhere. Your change was not applied.",
  APPROVAL_POLICY_STORAGE: "Check local storage and the audit log.",
  APPROVAL_POLICY_AUDIT_FAILED: "The policy was not changed and the failure could not be logged.",
  APPROVAL_AUTH_UNSUPPORTED: "This system does not support local identity verification.",
  APPROVAL_AUTH_UNAVAILABLE: "Verification is unavailable. Check Windows Hello settings.",
  APPROVAL_AUTH_NOT_INTERACTIVE: "Verify in the main OpsPub window in an active local session.",
  APPROVAL_AUTH_BUSY: "Verification is already in progress.",
  APPROVAL_AUTH_CANCELED: "Verification was canceled.",
  APPROVAL_AUTH_REJECTED: "Verification failed.",
  APPROVAL_AUTH_TIMEOUT: "Verification timed out.",
  APPROVAL_AUTH_CHANGED: "The verification target changed. Confirm again.",
};

export function ApprovalPolicySettings() {
  const language = useSettingsStore((state) => state.language);
  const t = (text: string) => translateSettings(text, language);
  const { policy, busy, saveError, readError, refresh, change } = useApprovalPolicyStore();
  function reason(error: CommandError) {
    if (!Object.prototype.hasOwnProperty.call(englishErrors, error.code)) return "";
    return language === "en-US" ? englishErrors[error.code] : error.message;
  }

  useEffect(() => { void refresh(); }, [refresh]);

  return <div className="flex flex-col gap-3 text-sm text-[var(--text-primary)]" aria-busy={!!busy}>
    {saveError && <Alert showIcon type={saveError.code === "APPROVAL_POLICY_CONFLICT" ? "warning" : "error"}
      title={reason(saveError) || t("未能确认保存结果。")}
      description={policy && t("已重新读取当前策略，请核对后重新选择。")} />}
    {readError && <Alert showIcon type="error" title={t("无法确认当前审批策略，请重新读取。")}
      description={reason(readError)}
      action={<Button size="small" onClick={() => void refresh()}>{t("重新读取")}</Button>} />}
    {busy && <div role="status" className="flex items-center gap-2">
      <Spin size="small" />{t(busy === "reading" ? "正在读取审批策略…" : "正在验证并保存…")}
    </div>}
    {policy && <>
      <Radio.Group aria-label={t("审批模式")} value={policy.mode} disabled={!!busy}
        className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,180px),1fr))] gap-3">
        {modes.map(([mode, label, detail]) => (
          <Radio key={mode} value={mode} onChange={() => void change(policy, { mode })}>
            <strong>{t(label)}</strong>
            <span className="mt-1 block text-xs leading-5 text-[var(--text-secondary)]">{t(detail)}</span>
          </Radio>
        ))}
      </Radio.Group>
      <div className="flex items-center justify-between gap-3 border-t border-[var(--border)] pt-3">
        <div>
          <strong>{t("生产环境双人审批")}</strong>
          <p className="mt-1 text-xs leading-5 text-[var(--text-secondary)]">{policy.mode === "dual"
            ? t("双人模式已覆盖所有审批。此开关保留切换模式前的偏好。")
            : t("开启后，生产环境中需要审批的普通操作也需双人复核。")}</p>
        </div>
        <Switch aria-label={t("生产环境双人审批")} checked={policy.productionDoubleApproval}
          disabled={!!busy || policy.mode === "dual"}
          onChange={(productionDoubleApproval) => void change(policy, { productionDoubleApproval })} />
      </div>
    </>}
    <Alert type="warning" showIcon title={t("生产环境中需要审批的高风险、风险未知或批量操作始终要求双人复核。当前 AI 审批入口无法验证第二人，会阻止所有需要双人复核的操作。原有禁止规则仍然有效。")} />
  </div>;
}
