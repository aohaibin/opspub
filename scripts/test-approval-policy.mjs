import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import { afterEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";

// 只为本测试解析 Vite 别名和无扩展名的 client，不加载应用入口。
const hooks = registerHooks({
  resolve(id, context, next) {
    if (id.startsWith("@/lib/api/")) return next(new URL("../src/" + id.slice(2) + ".ts", import.meta.url).href, context);
    return next(id === "./client" ? "./client.ts" : id, context);
  },
});
const { useApprovalPolicyStore: store } = await import("../src/store/approval-policy.ts");
const { approvalPolicyApi } = await import("../src/lib/api/config.ts");
hooks.deregister();
globalThis.window = {};
afterEach(() => {
  clearMocks();
  store.setState(store.getInitialState(), true);
});

const get = "get_approval_policy";
const set = "set_approval_policy";
const initial = { mode: "single", productionDoubleApproval: true, revision: "0" };
const next = { mode: "adaptive", productionDoubleApproval: false, revision: "rev-2" };
const state = store.getState;

test("dedicated IPC sends only the three allowed fields and no identity", async () => {
  const calls = [];
  mockIPC((name, args) => {
    calls.push([name, args ?? {}]);
    return initial;
  });
  await approvalPolicyApi.get();
  await approvalPolicyApi.set({ ...initial, actor: "fixture", verified: true, audit: "fixture" });
  assert.deepEqual(calls, [[get, {}], [set, { input: initial }]]);
});

test("no-op, duplicate click and remount cannot start extra writes or race an active save", async () => {
  const pending = Promise.withResolvers();
  const calls = [];
  mockIPC((name, args) => {
    calls.push([name, args ?? {}]);
    return name === get ? next : pending.promise;
  });
  await state().refresh();
  const base = state().policy;
  await state().change(base, { mode: "adaptive" });
  const saving = state().change(base, { mode: "dual" });
  await state().change(base, { productionDoubleApproval: true });
  await state().refresh();
  assert.equal(state().busy, "saving");
  assert.deepEqual(state().policy, next);
  const dual = { ...next, mode: "dual" };
  pending.resolve({ ...dual, revision: "rev-3" });
  await saving;
  assert.deepEqual(calls, [[get, {}], [set, { input: dual }]]);
  assert.deepEqual(state().policy, { ...dual, revision: "rev-3" });
  assert.equal(state().busy, null);
});

test("conflict reloads once, stale intent is discarded and a fresh choice uses the new revision", async () => {
  const calls = [];
  mockIPC((name, args) => {
    calls.push([name, args ?? {}]);
    if (name === get) return calls.length === 1 ? initial : next;
    if (calls.length === 2) throw JSON.stringify({ code: "APPROVAL_POLICY_CONFLICT", message: "changed" });
    return { ...args.input, revision: "rev-3" };
  });
  await state().refresh();
  const base = state().policy;
  await state().change(base, { mode: "dual" });
  await state().change(base, { mode: "dual" });
  assert.deepEqual(calls.map(([name]) => name), [get, set, get]);
  assert.deepEqual(state().policy, next);
  assert.equal(state().saveError.code, "APPROVAL_POLICY_CONFLICT");
  await state().change(state().policy, { productionDoubleApproval: true });
  assert.deepEqual(calls[3], [set, { input: { ...next, productionDoubleApproval: true } }]);
  assert.equal(state().saveError, null);
});

test("verification cancellation plus failed readback disables edits until manual reload", async () => {
  const calls = [];
  mockIPC((name) => {
    calls.push(name);
    if (name === set) throw { code: "APPROVAL_AUTH_CANCELED", message: "canceled" };
    if (calls.length === 3) throw { code: "APPROVAL_POLICY_STORAGE", message: "storage" };
    return initial;
  });
  await state().refresh();
  const base = state().policy;
  await state().change(base, { productionDoubleApproval: false });
  assert.equal(state().policy, null);
  assert.equal(state().saveError.code, "APPROVAL_AUTH_CANCELED");
  assert.equal(state().readError.code, "APPROVAL_POLICY_STORAGE");
  await state().change(base, { mode: "dual" });
  await state().refresh();
  assert.deepEqual(calls, [get, set, get, get]);
  assert.deepEqual(state().policy, initial);
});

test("malformed responses never supply fallback defaults or a writable revision", async () => {
  for (const bad of [null, { ...next, mode: "other" }, { ...next, productionDoubleApproval: null }, { ...initial, revision: "" }]) {
    mockIPC(() => bad);
    await state().refresh();
    assert.equal(state().policy, null);
    assert.ok(state().readError);
  }
});
