import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { databaseApi } from "../src/lib/api/database.ts";
import { resourceConnectionApi } from "../src/lib/api/resource-connection.ts";

globalThis.window = {};
afterEach(clearMocks);

test("resource wrappers match the IPC names and payloads", async () => {
  const input = { name: "Synthetic SQLite", serverId: 0, engine: "sqlite", host: "synthetic.sqlite", port: 0 };
  const connection = { id: 3, ...input, credentialsRef: "database-3", tlsConfig: "{}", sshTunnel: false };
  const probe = { ok: true, message: "资源连接成功", latencyMs: 1 };
  const capabilities = { testConnection: true };
  const page = { items: [connection], nextCursor: null };
  const draft = { kind: "draft", input };
  const saved = { kind: "saved", id: 3 };
  const engine = { kind: "engine", engine: "sqlite" };
  const calls = [
    ["list_resource_connections", {}, page, () => resourceConnectionApi.list()],
    ["list_resource_connections", { limit: 2, cursor: 4 }, page, () => resourceConnectionApi.list({ limit: 2, cursor: 4 })],
    ["test_resource_connection", { request: draft }, probe, () => resourceConnectionApi.test(draft)],
    ["test_resource_connection", { request: saved }, probe, () => resourceConnectionApi.test(saved)],
    ["save_resource_connection", { input }, connection, () => resourceConnectionApi.save(input)],
    ["update_resource_connection", { id: 3, input }, connection, () => resourceConnectionApi.update(3, input)],
    ["delete_resource_connection", { id: 3 }, true, () => resourceConnectionApi.remove(3)],
    ["get_resource_connection_capabilities", { request: engine }, capabilities, () => resourceConnectionApi.capabilities(engine)],
    ["get_resource_connection_capabilities", { request: saved }, capabilities, () => resourceConnectionApi.capabilities(saved)],
  ];
  let index = 0;
  mockIPC((name, payload) => {
    const [expectedName, expectedPayload, result] = calls[index++];
    assert.equal(name, expectedName);
    assert.deepEqual(JSON.parse(JSON.stringify(payload ?? {})), expectedPayload);
    return result;
  });
  for (const [, , result, invoke] of calls) {
    assert.deepEqual(await invoke(), result);
  }
  assert.equal(index, calls.length);
});

test("legacy test wrappers keep separate commands and the saved ID in draft input", async () => {
  const input = { name: "Legacy", serverId: 0, engine: "sqlite", host: "synthetic.sqlite", port: 0, connectionId: 3 };
  const calls = [];
  mockIPC((name, payload) => {
    calls.push([name, payload]);
    return { ok: true, message: "legacy message", latencyMs: null };
  });
  await databaseApi.testDraft(input);
  await databaseApi.testSaved(3);
  assert.deepEqual(calls, [
    ["test_database_connection", { input }],
    ["test_saved_database_connection", { id: 3 }],
  ]);
});

test("a retry after a lost save response keeps the same IPC request ID", async () => {
  const input = { name: "Synthetic", serverId: 1, engine: "mysql", host: "synthetic.invalid", port: 3306, password: "fixture value" };
  const requestId = "b2ed8899-54db-4152-bbe1-54de42d6210f";
  const result = { id: 3, credentialsRef: "database-3-fixture" };
  const calls = [];
  mockIPC((name, payload) => {
    assert.equal(name, "save_resource_connection");
    calls.push(payload);
    if (calls.length === 1) throw new Error("simulated lost IPC response after commit");
    return result;
  });
  await assert.rejects(resourceConnectionApi.save(input, requestId), /lost IPC response/);
  assert.deepEqual(await resourceConnectionApi.save(input, requestId), result);
  assert.deepEqual(calls, [{ input, requestId }, { input, requestId }]);
});
