import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { databaseApi } from "../src/lib/api/database.ts";
import { mongoBrowserApi } from "../src/lib/api/mongo-browser.ts";

globalThis.window = {};
afterEach(clearMocks);

test("MongoDB sends only typed browse targets with explicit limits and cursors", async () => {
  const calls = [];
  const database = "fixture_database";
  const collection = "记录 with spaces";
  const replies = [
    { items: [database], nextCursor: null, limitReached: false, truncated: false, exportToken: null },
    { items: [collection], nextCursor: null, limitReached: false, truncated: false, exportToken: null },
    { items: [{ _id: { $oid: "000000000000000000000001" }, total: { $numberLong: "9007199254740993" } }], nextCursor: 16, limitReached: false, truncated: true, exportToken: "6f14cd06-394c-478b-8938-5ffe412df235" },
    { items: [], nextCursor: null, limitReached: false, truncated: false, exportToken: null },
  ];
  mockIPC((command, payload) => {
    calls.push([command, payload]);
    return replies[calls.length - 1];
  });
  assert.deepEqual(await mongoBrowserApi.databases(23, null), replies[0]);
  assert.deepEqual(await mongoBrowserApi.collections(23, database, null), replies[1]);
  assert.deepEqual(await mongoBrowserApi.documents(23, database, collection, 15, 10), replies[2]);
  assert.deepEqual(await mongoBrowserApi.documents(23, database, collection, 16, 10), replies[3]);
  assert.deepEqual(calls, [
    ["browse_mongo", { connectionId: 23, target: { kind: "databases" }, cursor: null, limit: 25 }],
    ["browse_mongo", { connectionId: 23, target: { kind: "collections", database }, cursor: null, limit: 25 }],
    ["browse_mongo", { connectionId: 23, target: { kind: "documents", database, collection }, cursor: 15, limit: 10 }],
    ["browse_mongo", { connectionId: 23, target: { kind: "documents", database, collection }, cursor: 16, limit: 10 }],
  ]);
});

test("MongoDB export IPC carries only the connection and backend snapshot token", async () => {
  const exportToken = "6f14cd06-394c-478b-8938-5ffe412df235";
  let cancelled = false;
  mockIPC((command, payload) => {
    assert.equal(command, "export_mongo_page");
    assert.deepEqual(payload, { connectionId: 23, exportToken });
    return cancelled ? null : 2;
  });
  assert.equal(await mongoBrowserApi.exportPage(23, exportToken), 2);
  cancelled = true;
  assert.equal(await mongoBrowserApi.exportPage(23, exportToken), null);
});

test("the original MongoDB IPC names, arguments and response shapes still work", async () => {
  const items = [{ name: "fixture_items", documentCount: null }];
  const documents = '[{"value":"fixture"}]';
  mockIPC((command, payload) => {
    if (command === "list_mongo_collections") {
      assert.deepEqual(payload, { connectionId: 23 });
      return items;
    }
    assert.equal(command, "query_mongo_collection");
    assert.deepEqual(payload, { connectionId: 23, collection: "fixture_items", limit: 100 });
    return documents;
  });
  assert.deepEqual(await databaseApi.mongoCollections(23), items);
  assert.equal(await databaseApi.mongoQuery(23, "fixture_items"), documents);
});
