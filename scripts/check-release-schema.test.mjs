import test from "node:test";
import assert from "node:assert/strict";
import { assertCompatible, schemaVersion } from "./check-release-schema.mjs";

test("reject outdated binary, missing migration and downgrade", () => {
  assert.throws(() => assertCompatible(32, 32, 32, 33), /v33.*v32/);
  assert.throws(() => assertCompatible(32, 32, 33, null), /工作区/);
  assert.throws(() => assertCompatible(32, 33, 32, null), /回退/);
  assertCompatible(33, 32, 33, 33);
  assertCompatible(33, 32, 33, null);
});

test("read schema constant only, fail closed on unknown declaration", () => {
  assert.equal(schemaVersion("// 32\npub const SCHEMA_VERSION: i32 = 33;"), 33);
  assert.throws(() => schemaVersion("// pub const SCHEMA_VERSION: i32 = 32;"));
});
