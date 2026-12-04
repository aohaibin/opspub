import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { databaseApi } from "../src/lib/api/database.ts";
import { connectionDefaults, connectionInput, engineOption } from "../src/pages/database/connection-model.ts";
import { searchPageCsv } from "../src/pages/database/search-export.ts";

globalThis.window = {};
afterEach(clearMocks);

test("Elasticsearch and OpenSearch connect through the isolated search resource category", () => {
  assert.deepEqual(engineOption("Elasticsearch"), {
    value: "elasticsearch", label: "Elasticsearch", category: "search", port: 9200, user: "elastic",
  });
  assert.deepEqual(connectionDefaults("opensearch", 9), {
    category: "search", engine: "opensearch", serverId: 9, host: "127.0.0.1", port: 9200,
    username: "admin", dbIndex: 0, sshTunnel: true,
  });
  assert.equal(connectionInput({
    name: "search", category: "search", engine: "elasticsearch", serverId: 9,
    host: "fixture.invalid", port: 9200, username: "fixture-user", password: "fixture-secret",
  }).password, "fixture-secret");
});

test("search API wrappers keep command payloads bounded to their typed inputs", async () => {
  const response = {
    health: { cluster_name: "fixture" },
    indices: [{ index: "logs", health: "green", status: "open", docsCount: 2, storeSize: "1kb" }],
    mapping: { logs: { mappings: { properties: { message: { type: "text" } } } } },
    page: { index: "logs", items: [{ _id: "1", _source: { message: "fixture" } }], total: 1, from: 0, size: 25, hasMore: false },
  };
  const expected = [
    ["search_cluster_health", { connectionId: 9 }, response.health],
    ["list_search_indices", { connectionId: 9 }, response.indices],
    ["get_search_mapping", { connectionId: 9, index: "logs" }, response.mapping],
    ["search_documents", { connectionId: 9, index: "logs", query: "{}", from: 0, size: 25 }, response.page],
  ];
  let current = 0;
  mockIPC((command, payload) => {
    const [expectedCommand, expectedPayload, reply] = expected[current++];
    assert.equal(command, expectedCommand);
    assert.deepEqual(JSON.parse(JSON.stringify(payload)), expectedPayload);
    return reply;
  });
  assert.deepEqual(await databaseApi.searchClusterHealth(9), response.health);
  assert.deepEqual(await databaseApi.searchIndices(9), response.indices);
  assert.deepEqual(await databaseApi.searchMapping(9, "logs"), response.mapping);
  assert.deepEqual(await databaseApi.searchDocuments(9, "logs", "{}", 0, 25), response.page);
  assert.equal(current, expected.length);
});

test("current-page CSV neutralizes formula prefixes in IDs and nested remote strings", () => {
  const formulaIds = [
    "=1+1",
    "+1+1",
    "-1+1",
    "@SUM(1,1)",
    " \t=2+2",
    "\r\n+3+3",
    "\u0001-4+4",
    "\uFEFF@SUM(5,5)",
    "\t=HYPERLINK(\"https://invalid\",\"open\"),quoted\r\ncontinued",
  ];
  const originalSource = {
    nested: {
      formula: " \n@SUM(1,1)",
      command: "\u0001+1+1",
    },
    readable: 'quoted, text "with quotes" and\nnewline',
  };
  const items = [
    ...formulaIds.map((_id) => ({ _id, _source: { value: "ordinary text" } })),
    { _id: "safe-id", _source: originalSource },
  ];
  const rows = parseCsv(searchPageCsv(items));

  assert.deepEqual(rows[0], ["_id", "_source"]);
  for (let index = 0; index < formulaIds.length; index += 1) {
    assert.equal(rows[index + 1][0], `'${formulaIds[index]}`);
  }
  const nestedSource = JSON.parse(rows.at(-1)[1]);
  assert.equal(nestedSource.nested.formula, "' \n@SUM(1,1)");
  assert.equal(nestedSource.nested.command, "'\u0001+1+1");
  assert.equal(nestedSource.readable, originalSource.readable);
  assert.deepEqual(items.at(-1)._source, originalSource);
  const jsonExport = JSON.parse(JSON.stringify(items.at(-1)));
  assert.equal(jsonExport._source.nested.formula, " \n@SUM(1,1)");
});

test("sanitized SearchPage keys stay secret-free in CSV and structured JSON exports", () => {
  const items = [{
    _id: "[REDACTED]",
    _source: {
      "[REDACTED]": "value [REDACTED]",
      "[REDACTED]#2": "existing value",
      nested: { "child-[REDACTED]": "nested [REDACTED]", message: "ordinary text" },
      array: [{ "array-[REDACTED]": "array value [REDACTED]" }],
    },
  }];
  const csv = searchPageCsv(items);
  const csvRows = parseCsv(csv);
  const json = JSON.stringify(items, null, 2);

  assert.equal(csv.includes("fixture-secret"), false);
  assert.equal(json.includes("fixture-secret"), false);
  assert.deepEqual(JSON.parse(csvRows[1][1]), items[0]._source);
  assert.deepEqual(JSON.parse(json), items);
  assert.equal(items[0]._source.nested.message, "ordinary text");
});

function parseCsv(text) {
  const rows = [];
  let row = [];
  let cell = "";
  let quoted = false;
  for (let index = 0; index < text.length; index += 1) {
    const character = text[index];
    if (quoted) {
      if (character === '"' && text[index + 1] === '"') {
        cell += '"';
        index += 1;
      } else if (character === '"') {
        quoted = false;
      } else {
        cell += character;
      }
    } else if (character === '"' && cell.length === 0) {
      quoted = true;
    } else if (character === ",") {
      row.push(cell);
      cell = "";
    } else if (character === "\r" && text[index + 1] === "\n") {
      row.push(cell);
      rows.push(row);
      row = [];
      cell = "";
      index += 1;
    } else {
      cell += character;
    }
  }
  if (quoted) throw new Error("CSV fixture ended inside a quoted cell");
  if (cell || row.length) {
    row.push(cell);
    rows.push(row);
  }
  return rows;
}
