import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { databaseApi } from "../src/lib/api/database.ts";
import { connectionIssue } from "../src/pages/database/connection-model.ts";

globalThis.window = {};
afterEach(clearMocks);

test("Redis browser keeps cursor strings and the original Redis IPC contracts", async () => {
  const position = { cursor: "18446744073709551615", offset: 0, pagesScanned: 99, signature: "fixture-signature" };
  const page = { keys: ["fixture:key"], nextPosition: position, omittedKeys: 0, budgetExhausted: false };
  const limitPage = { ...page, nextPosition: null, budgetExhausted: true };
  const detail = { keyType: "string", ttlSeconds: -1, value: "", truncated: false };
  const legacyValue = "x".repeat(8192) + "\n";
  const oldList = [{ key: "fixture:key", keyType: "unknown" }];
  const calls = [
    ["scan_redis_keys", { connectionId: 3, pattern: "fixture:*", position: null }, page, () => databaseApi.redisScan(3, "fixture:*", null)],
    ["scan_redis_keys", { connectionId: 3, pattern: "fixture:*", position }, limitPage, () => databaseApi.redisScan(3, "fixture:*", position)],
    ["scan_redis_keys", { connectionId: 3, pattern: "fixture:*", position: null }, page, () => databaseApi.redisScan(3, "fixture:*", null)],
    ["inspect_redis_key", { connectionId: 3, key: "fixture:key" }, detail, () => databaseApi.redisInspect(3, "fixture:key")],
    ["list_redis_keys", { connectionId: 3, pattern: "*", limit: 200 }, oldList, () => databaseApi.redisKeys(3)],
    ["get_redis_value", { connectionId: 3, key: "fixture:key" }, legacyValue, () => databaseApi.redisValue(3, "fixture:key")],
  ];

  let index = 0;
  mockIPC((name, payload) => {
    const [expectedName, expectedPayload, result] = calls[index++];
    assert.equal(name, expectedName);
    assert.deepEqual(payload, expectedPayload);
    return result;
  });
  for (const [, , result, invoke] of calls) {
    assert.deepEqual(await invoke(), result);
  }
  assert.equal(index, calls.length);
});

test("rejected --json maps to a Redis CLI upgrade message", async () => {
  mockIPC(() => {
    throw { code: "DRIVER_MISSING", message: "fixture raw diagnostic" };
  });
  await assert.rejects(databaseApi.redisScan(3, "*", null), (failure) => {
    assert.deepEqual(connectionIssue(failure, "fallback"), {
      kind: "unsupported",
      text: "远端 redis-cli 不支持 --json。请升级到支持该选项的版本后重新搜索。",
    });
    return true;
  });
});
