import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { databaseApi } from "../src/lib/api/database.ts";
import { connectionDefaults, connectionEditFields, connectionInput, matchesSavedTarget } from "../src/pages/database/connection-model.ts";

globalThis.window = {};
afterEach(clearMocks);

test("MinIO IPC forwards only an opaque browse cursor with the same prefix and page size", async () => {
  const bucket = "fixture-bucket";
  const key = "a/对象 ?#.txt";
  const cursor = "6f14cd06-394c-478b-8938-5ffe412df235";
  const prefix = "a/雪+?";
  const page = { bucket, items: [{ key, size: 2 }], nextCursor: cursor, truncated: false };
  const last = { bucket, items: [], nextCursor: null, truncated: true };
  const calls = [];
  mockIPC((command, args) => {
    calls.push([command, args]);
    return {
      test_saved_database_connection: { ok: true },
      list_minio_buckets: [{ name: bucket, creationDate: null }],
      list_minio_objects: args.cursor ? last : page,
      get_minio_object_metadata: { bucket, key, contentLength: 2 },
    }[command];
  });
  assert.deepEqual(await databaseApi.testSaved(8), { ok: true });
  assert.equal((await databaseApi.minioBuckets(8))[0].name, bucket);
  assert.deepEqual(await databaseApi.minioObjects(8, bucket, null, 50, prefix), page);
  assert.deepEqual(await databaseApi.minioObjects(8, bucket, page.nextCursor, 50, prefix), last);
  assert.equal((await databaseApi.minioObjectMetadata(8, bucket, key)).contentLength, 2);
  assert.deepEqual(calls, [
    ["test_saved_database_connection", { id: 8 }],
    ["list_minio_buckets", { connectionId: 8 }],
    ["list_minio_objects", { connectionId: 8, bucket, cursor: null, limit: 50, prefix }],
    ["list_minio_objects", { connectionId: 8, bucket, cursor, limit: 50, prefix }],
    ["get_minio_object_metadata", { connectionId: 8, bucket, key }],
  ]);
});

test("MinIO download leaves the local path and object bytes outside IPC", async () => {
  let result = null;
  mockIPC((command, args) => {
    assert.equal(command, "download_minio_object");
    assert.deepEqual(args, { connectionId: 8, bucket: "fixture-bucket", key: "folder/file" });
    return result;
  });
  assert.equal(await databaseApi.downloadMinioObject(8, "fixture-bucket", "folder/file"), null);
  result = { bytesWritten: 16 };
  assert.deepEqual(await databaseApi.downloadMinioObject(8, "fixture-bucket", "folder/file"), result);
});

test("MinIO defaults to HTTPS and preserves the saved protocol until the user changes it", () => {
  const fields = { ...connectionDefaults("minio"), name: "fixture", username: "fixture-access", databaseName: "" };
  assert.equal(fields.serverId, 0);
  assert.equal(fields.sshTunnel, false);
  assert.equal(fields.minioTlsEnabled, true);
  assert.equal(connectionInput(fields).minioTlsEnabled, undefined);
  const saved = { ...connectionInput(fields), dbIndex: 0, tlsConfig: '{"enabled":false}' };
  const editing = connectionEditFields(saved);
  const unchanged = connectionInput(editing, saved);
  assert.equal(editing.minioTlsEnabled, false);
  assert.equal(unchanged.minioTlsEnabled, undefined);
  assert.equal(matchesSavedTarget(unchanged, saved), true);
  const changed = connectionInput({ ...editing, minioTlsEnabled: true }, saved);
  assert.equal(changed.minioTlsEnabled, true);
  assert.equal(matchesSavedTarget(changed, saved), false);
});
