/** 应用配置 */
export interface AppConfig {
  key: string;
  value: string;
}

export interface ApprovalPolicy {
  mode: "single" | "dual" | "adaptive";
  productionDoubleApproval: boolean;
  revision: string;
}
