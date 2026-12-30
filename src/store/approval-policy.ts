import { create } from "zustand";
import { parseCommandError, type CommandError } from "@/lib/api/client";
import { approvalPolicyApi } from "@/lib/api/config";
import type { ApprovalPolicy } from "@/types/config";

type Change = Pick<ApprovalPolicy, "mode"> | Pick<ApprovalPolicy, "productionDoubleApproval">;

interface ApprovalPolicyStore {
  policy: ApprovalPolicy | null;
  busy: "reading" | "saving" | null;
  readError: CommandError | null;
  saveError: CommandError | null;
  refresh: () => Promise<void>;
  change: (base: ApprovalPolicy, change: Change) => Promise<void>;
}

// 两个入口共用同一次系统验证。切换页面时不取消在途写入，也不从本地缓存恢复策略。
export const useApprovalPolicyStore = create<ApprovalPolicyStore>((set, get) => {
  async function load(saveError: CommandError | null) {
    set({ busy: "reading", policy: null, readError: null, saveError });
    try {
      set({ policy: await approvalPolicyApi.get(), busy: null });
    } catch (error) {
      set({ readError: parseCommandError(error), busy: null });
    }
  }

  return {
    policy: null,
    busy: null,
    readError: null,
    saveError: null,
    async refresh() {
      if (!get().busy) await load(null);
    },
    async change(base, change) {
      // 旧控件的操作不能套用回读后的版本。同步占用，防止重绘前重复触发。
      if (get().busy || get().policy !== base) return;
      const input = { ...base, ...change };
      if (base.mode === input.mode && base.productionDoubleApproval === input.productionDoubleApproval) return;
      set({ busy: "saving", saveError: null });
      try {
        set({ policy: await approvalPolicyApi.set(input), busy: null });
      } catch (error) {
        // 失败或响应丢失后只回读，冲突也必须由用户重新选择。
        await load(parseCommandError(error));
      }
    },
  };
});
