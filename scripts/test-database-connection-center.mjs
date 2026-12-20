import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { afterEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { databaseApi } from "../src/lib/api/database.ts";
import { resourceConnectionApi } from "../src/lib/api/resource-connection.ts";
import { classifyDatabaseSql, executeDatabaseSql } from "../src/pages/database/database-sql-access.ts";
import {
  CONNECTION_ENGINES,
  connectionDefaults,
  connectionEngineLabel,
  connectionWorkspace,
  connectionEditFields,
  connectionInput,
  connectionIssue,
  databaseMutationState,
  engineOption,
  filterConnections,
  matchesSavedTarget,
  tlsLabel,
} from "../src/pages/database/connection-model.ts";

globalThis.window = {};
afterEach(clearMocks);

const require = createRequire(import.meta.url);
const requireAntdDependency = createRequire(require.resolve("antd"));
const { FormStore } = requireAntdDependency("@rc-component/form/lib/hooks/useForm");
const { HOOK_MARK } = requireAntdDependency("@rc-component/form/lib/FieldContext");

function editForm(saved, fields) {
  const store = new FormStore(() => {});
  // The fixture has no watchers. Skip the browser notification channel, whose Node ports stay open.
  store.notifyWatch = () => {};
  const form = store.getForm();
  const { setInitialValues, registerField } = form.getInternalHooks(HOOK_MARK);
  setInitialValues(connectionEditFields(saved), true);
  for (const name of fields) {
    registerField({ props: {}, getNamePath: () => [name], isList: () => false, onStoreChange: () => {} });
  }
  return form;
}

test("all existing engines have a category and the correct connection defaults", () => {
  assert.deepEqual(Object.fromEntries(CONNECTION_ENGINES.map(({ value, port }) => [value, port])), {
    mysql: 3306, mariadb: 3306, tidb: 4000, postgresql: 5432, sqlite: 0, oracle: 1521,
    sqlserver: 1433, dm: 5236, clickhouse: 8123, redis: 6379, mongodb: 27017,
    elasticsearch: 9200, opensearch: 9200, minio: 9000,
  });
  assert.equal(connectionDefaults("TiDB", 12).engine, "tidb");
  assert.equal(connectionDefaults("mssql", 12).engine, "sqlserver");
  assert.equal(connectionDefaults("Redis", 12).category, "key-value");
  assert.equal(connectionDefaults("MongoDB", 12).category, "document");
  assert.equal(connectionDefaults("Elasticsearch", 12).category, "search");
  assert.equal(connectionDefaults("OpenSearch", 12).port, 9200);
  assert.equal(connectionDefaults("达梦", 12).engine, "dm");
  assert.equal(connectionDefaults("SQLite", 12).serverId, 0);
});

test("read-only capability matrix blocks TiDB mutations without changing MySQL approval flow", () => {
  const tidb = databaseMutationState({ executeWrite: false, schemaMutation: false });
  assert.deepEqual(tidb, {
    executeWrite: false,
    schemaMutation: false,
    status: "unsupported",
    message: "当前连接为只读，不支持写入、DDL、结构修改或数据库删除。需要审批的变更请使用具备写权限的连接。",
  });
  assert.equal(databaseMutationState({ executeWrite: true, schemaMutation: true }).status, "allowed");
  assert.equal(databaseMutationState({ executeWrite: false, schemaMutation: true }).status, "unsupported");
  assert.equal(databaseMutationState({ executeWrite: true, schemaMutation: false }).status, "unsupported");
  assert.equal(databaseMutationState(undefined).status, "allowed");
});

test("TiDB SQL access denies writes and unknown syntax before IPC while SELECT and MySQL reach IPC", async () => {
  const tidbCapabilities = { executeRead: true, executeWrite: false, schemaMutation: false };
  const invoked = [];
  const blocked = [];
  mockIPC((command, args) => {
    invoked.push({ command, args });
    return { columns: ["value"], rows: [["1"]], affectedRows: 0, timeMs: 1 };
  });
  const run = (capabilities, sql) => executeDatabaseSql(
    capabilities,
    sql,
    () => databaseApi.query(31, sql, "fixture"),
    (reason) => blocked.push({ sql, reason }),
  );

  for (const sql of [
    "INSERT INTO fixture_table VALUES (1)",
    "UPDATE fixture_table SET value = 1",
    "DELETE FROM fixture_table",
    "CREATE TABLE fixture_table (id INT)",
    "ALTER TABLE fixture_table ADD COLUMN value INT",
    "SELECT 1; DELETE FROM fixture_table",
    "PRAGMA user_version",
    "SELECT FROM",
  ]) {
    const result = await run(tidbCapabilities, sql);
    assert.deepEqual(result, { executed: false }, sql);
  }
  assert.equal(invoked.length, 0);
  assert.equal(blocked.length, 8);
  assert.match(blocked.find(({ sql }) => sql.startsWith("INSERT"))?.reason ?? "", /不支持执行写入/);
  assert.match(blocked.find(({ sql }) => sql.startsWith("CREATE"))?.reason ?? "", /不支持执行 DDL/);
  assert.equal(blocked.at(-1).reason.includes("无法确认"), true);

  assert.equal(classifyDatabaseSql("SELECT 'DELETE FROM fixture_table' AS value;"), "read");
  assert.equal(classifyDatabaseSql("WITH sample AS (SELECT 1) SELECT * FROM sample"), "read");
  assert.equal(classifyDatabaseSql("SHOW TABLES"), "read");
  assert.equal((await run(tidbCapabilities, "SELECT 1")).executed, true);
  assert.deepEqual(invoked.map(({ command }) => command), ["execute_database_query"]);

  const mysqlResult = await run({ executeRead: true, executeWrite: true, schemaMutation: true }, "UPDATE fixture_table SET value = 1");
  assert.equal(mysqlResult.executed, true);
  assert.equal(invoked.length, 2);
  assert.equal(blocked.length, 8);
});

test("TiDB SQL gate fails closed on malformed syntax and preserves valid read forms", async () => {
  const tidbCapabilities = { executeRead: true, executeWrite: false, schemaMutation: false };
  let ipcCount = 0;
  mockIPC((command, args) => {
    ipcCount += 1;
    assert.equal(command, "execute_database_query");
    assert.equal(args.request.connectionId, 31);
    return { columns: ["value"], rows: [["1"]], affectedRows: 0, timeMs: 1 };
  });

  const samples = [
    { sql: "SELECT 1 FROM", classification: "unknown", ipc: 0 },
    { sql: "SELECT , 1", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1 WHERE ()", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1 WHERE 1 = FROM fixture_table", classification: "unknown", ipc: 0 },
    { sql: "SELECT (1 + )", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1 WHERE (value = )", classification: "unknown", ipc: 0 },
    { sql: "SELECT COUNT(,) FROM fixture_table", classification: "unknown", ipc: 0 },
    { sql: "SELECT COALESCE(value, ) FROM fixture_table", classification: "unknown", ipc: 0 },
    { sql: "WITH c AS (SELECT 1)", classification: "unknown", ipc: 0 },
    { sql: "WITH c AS () SELECT 1", classification: "unknown", ipc: 0 },
    { sql: "WITH c AS (SELECT , 1) SELECT 1", classification: "unknown", ipc: 0 },
    { sql: "WITH c AS (SELECT 1 FROM) SELECT 1", classification: "unknown", ipc: 0 },
    { sql: "WITH c(value,) AS (SELECT 1) SELECT value FROM c", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1 UNION ALL SELECT , 2", classification: "unknown", ipc: 0 },
    { sql: "EXPLAIN SELECT v FROM", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1\0 OR 1 = 1", classification: "unknown", ipc: 0 },
    { sql: "SELECT 'hidden\0nul' AS marker", classification: "unknown", ipc: 0 },
    { sql: "SHOW WAT", classification: "unknown", ipc: 0 },
    { sql: "SHOW TABLES garbage", classification: "unknown", ipc: 0 },
    { sql: "SHOW TABLES WHERE ()", classification: "unknown", ipc: 0 },
    { sql: "SHOW CREATE TABLE fixture_table garbage", classification: "unknown", ipc: 0 },
    { sql: "SHOW TABLES LIKE 'fixture%' garbage", classification: "unknown", ipc: 0 },
    { sql: "SHOW WARNINGS LIMIT 1 2", classification: "unknown", ipc: 0 },
    { sql: "DESCRIBE fixture_table value garbage", classification: "unknown", ipc: 0 },
    { sql: "DESCRIBE FROM", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1--2; SELECT 3", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1; SELECT 3", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1 /* unterminated", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1 FROM 'fixture_table'", classification: "unknown", ipc: 0 },
    { sql: "SELECT 1 WHERE = 1", classification: "unknown", ipc: 0 },
    { sql: "EXPLAIN SELECT 1", classification: "read", ipc: 1 },
    { sql: "SELECT COUNT(*) FROM fixture_table", classification: "read", ipc: 1 },
    { sql: "SELECT fixture_table.*, (value * 2) FROM fixture_table WHERE (value >= 1 AND value != -2)", classification: "read", ipc: 1 },
    { sql: "SELECT COALESCE(value, 0) FROM fixture_table WHERE value <=> NULL", classification: "read", ipc: 1 },
    { sql: "SELECT (1 + -2), NOW(), COUNT(DISTINCT value) FROM fixture_table", classification: "read", ipc: 1 },
    { sql: "SELECT 1 WHERE -1 < 0", classification: "read", ipc: 1 },
    { sql: "SELECT 1 WHERE +1 > 0", classification: "read", ipc: 1 },
    { sql: "SELECT SUBSTRING('abc' FROM 2)", classification: "read", ipc: 1 },
    { sql: "EXPLAIN SELECT SUBSTRING('abc' FROM 2)", classification: "read", ipc: 1 },
    { sql: "SELECT TRIM(BOTH 'x' FROM 'xabcx')", classification: "read", ipc: 1 },
    { sql: "SELECT COUNT(*) FROM 合成表", classification: "read", ipc: 1 },
    { sql: "SELECT 1 UNION ALL SELECT DISTINCT 2", classification: "read", ipc: 1 },
    { sql: "SHOW CREATE TABLE fixture_table", classification: "read", ipc: 1 },
    { sql: "SHOW TABLES", classification: "read", ipc: 1 },
    { sql: "SHOW FULL COLUMNS FROM `fixture`.`fixture_table` LIKE 'value%'", classification: "read", ipc: 1 },
    { sql: "SHOW SESSION VARIABLES WHERE Variable_name = 'sql_mode'", classification: "read", ipc: 1 },
    { sql: "SHOW WARNINGS LIMIT 1, 2", classification: "read", ipc: 1 },
    { sql: "DESCRIBE `fixture`.`fixture_table` value", classification: "read", ipc: 1 },
    { sql: "DESCRIBE `from`", classification: "read", ipc: 1 },
    { sql: "WITH sample AS (SELECT 1) SELECT * FROM sample", classification: "read", ipc: 1 },
    { sql: "WITH sample(value) AS (SELECT 1), nested AS (WITH c AS (SELECT 2) SELECT * FROM c) SELECT * FROM sample", classification: "read", ipc: 1 },
    { sql: "SELECT 'FROM; -- /*' AS marker", classification: "read", ipc: 1 },
    { sql: "SELECT 1 /* ; */", classification: "read", ipc: 1 },
    { sql: "SELECT 1 -- trailing comment\n", classification: "read", ipc: 1 },
    { sql: "SELECT 1; -- terminal comment", classification: "read", ipc: 1 },
  ];

  let totalIpc = 0;
  for (const sample of samples) {
    const before = ipcCount;
    const classification = classifyDatabaseSql(sample.sql);
    const result = await executeDatabaseSql(
      tidbCapabilities,
      sample.sql,
      () => databaseApi.query(31, sample.sql, "fixture"),
      () => {},
    );
    const ipcDelta = ipcCount - before;
    console.info(`[sql-gate] ${JSON.stringify({ sql: sample.sql, classification, ipc: ipcDelta })}`);
    assert.equal(classification, sample.classification, sample.sql);
    assert.equal(ipcDelta, sample.ipc, sample.sql);
    assert.equal(result.executed, sample.ipc === 1, sample.sql);
    totalIpc += ipcDelta;
  }
  assert.equal(ipcCount, totalIpc);
});

test("saved middleware is classified by protocol before legacy category or capability metadata", () => {
  const middleware = {
    Kafka: "messaging", RabbitMQ: "messaging", MQTT: "messaging", NATS: "messaging",
    Consul: "infrastructure", ZooKeeper: "infrastructure",
  };
  for (const [label, workspace] of Object.entries(middleware)) {
    const engine = " " + label.toUpperCase() + " ";
    for (const category of [undefined, null, "sql", "search", "message-queue", "infrastructure"]) {
      assert.equal(connectionWorkspace({ engine, category, capabilities: { listNamespaces: true, export: true } }), workspace);
    }
    assert.equal(connectionEngineLabel(engine), label);
    assert.equal(engineOption(engine), undefined);
  }
});

test("mixed saved resources keep existing database workspaces and isolate unknown engines", () => {
  const connections = [
    [{ engine: "mssql" }, "sql"],
    [{ engine: "postgres", category: "sql" }, "sql"],
    [{ engine: "tidb", category: "sql", capabilities: { executeWrite: false, schemaMutation: false } }, "sql"],
    [{ engine: "Redis", category: "sql" }, "redis"],
    [{ engine: "mongo" }, "mongodb"],
    [{ engine: "OpenSearch", category: "sql" }, "search"],
    [{ engine: "minio" }, "minio"],
    [{ engine: "unknown-broker", category: "message-queue" }, "messaging"],
    [{ engine: "unknown-service", category: "infrastructure" }, "infrastructure"],
    [{ engine: "unknown-resource", category: "sql" }, "unsupported"],
    [{ engine: "old-middleware", category: "middleware" }, "unsupported"],
    [{ engine: "postgres", category: "message-queue" }, "messaging"],
  ];
  for (const [record, workspace] of connections) assert.equal(connectionWorkspace(record), workspace);
});
test("conditionally hidden fields do not reach the existing input contract", () => {
  const fields = {
    name: " Synthetic ", serverId: 12, host: "db.invalid", path: "synthetic.db",
    port: 6379, username: "fixture", databaseName: "synthetic", dbIndex: 0,
    password: "fixture value", sshTunnel: true, prodDbList: "0,1",
    prodDatabases: "core", aiTier: "readonly", isProdProtect: true,
  };
  const sqlite = connectionInput({ ...fields, category: "sql", engine: "sqlite" });
  assert.equal(sqlite.name, "Synthetic");
  assert.deepEqual([sqlite.host, sqlite.port, sqlite.serverId, sqlite.password, sqlite.sshTunnel], ["synthetic.db", 0, 0, undefined, false]);
  assert.equal(sqlite.isProdProtect, true);
  assert.equal(sqlite.aiTier, "readonly");
  const redis = connectionInput({ ...fields, category: "key-value", engine: "redis" });
  assert.equal(redis.databaseName, undefined);
  assert.equal(redis.username, undefined);
  assert.equal(redis.dbIndex, 0);
  assert.equal(redis.prodDbList, "0,1");
  assert.equal(redis.sshTunnel, true);
  const oracle = connectionInput({ ...fields, category: "sql", engine: "oracle", port: 1521, password: "" });
  assert.equal(oracle.databaseName, "synthetic");
  assert.equal(oracle.dbIndex, undefined);
  assert.equal(oracle.prodDbList, undefined);
  assert.equal(oracle.password, undefined);
  assert.ok(!("connectionId" in oracle));
  assert.ok(!("tlsConfig" in oracle));
});

test("SQLite rename preserves both unregistered production lists in update IPC", async () => {
  const saved = {
    name: "Original", id: 9, engine: "sqlite", category: "sql", host: "synthetic.db",
    serverId: 0, port: 0, isProdProtect: true, prodDatabases: "legacy, staging ; legacy",
    prodDbList: "0, 2", aiTier: "restricted",
  };
  const form = editForm(saved, ["name", "engine", "category", "serverId", "path", "isProdProtect", "aiTier"]);
  form.setFieldValue("name", "Renamed");
  const values = await form.validateFields();
  assert.ok(!("prodDatabases" in values));
  assert.ok(!("prodDbList" in values));
  mockIPC((command, args) => {
    assert.equal(command, "update_resource_connection");
    assert.equal(args.id, saved.id);
    const payload = JSON.parse(JSON.stringify(args.input));
    assert.equal(payload.name, "Renamed");
    assert.equal(payload.isProdProtect, true);
    assert.equal(payload.prodDatabases, saved.prodDatabases);
    assert.equal(payload.prodDbList, saved.prodDbList);
    return { ...saved, ...payload };
  });
  await resourceConnectionApi.update(saved.id, connectionInput(values, saved));
});

test("clearing a visible production list preserves the other stored list", () => {
  const saved = { isProdProtect: true, prodDatabases: "alpha", prodDbList: "0, 2" };
  const shared = { name: "Renamed", serverId: 12, host: "db.invalid", isProdProtect: false };
  const redis = connectionInput({ ...shared, category: "key-value", engine: "redis", prodDbList: "" }, saved);
  assert.deepEqual([redis.prodDatabases, redis.prodDbList, redis.isProdProtect], ["alpha", "", false]);
  const sql = connectionInput({ ...shared, category: "sql", engine: "mysql", prodDatabases: "" }, saved);
  assert.deepEqual([sql.prodDatabases, sql.prodDbList, sql.isProdProtect], ["", "0, 2", false]);
});

test("raw legacy records resolve to available tree labels, form engines and compatible probe/update IPC", async () => {
  const aliases = [
    ["postgres", "postgresql", "sql", "PostgreSQL", 5432],
    [" PostgreSQL ", "postgresql", "sql", "PostgreSQL", 5432],
    ["mongo", "mongodb", "document", "MongoDB", 27017],
    ["sql_server", "sqlserver", "sql", "Microsoft SQL Server", 1433],
    ["sql-server", "sqlserver", "sql", "Microsoft SQL Server", 1433],
    [" MssQL ", "sqlserver", "sql", "Microsoft SQL Server", 1433],
    ["达梦", "dm", "sql", "达梦 DM", 5236],
  ];
  for (const [alias, canonical, category, label, port] of aliases) {
    const saved = {
      id: 3, name: "Legacy", engine: alias, category: "sql", host: "db.invalid", port, serverId: 1,
      username: "test", databaseName: "fixture", dbIndex: 0, sshTunnel: true,
    };
    const form = editForm(saved, ["name", "engine", "category", "host", "port", "serverId", "username", "databaseName", "sshTunnel"]);
    assert.equal(engineOption(saved.engine).label, label);
    assert.equal(form.getFieldValue("category"), category);
    assert.equal(engineOption(form.getFieldValue("engine")).value, canonical);
    const values = await form.validateFields();
    const calls = [];
    mockIPC((command, args) => {
      calls.push(command);
      if (command === "test_saved_database_connection") {
        assert.deepEqual(args, { id: saved.id });
        return { ok: true, message: "fixture", latencyMs: 1 };
      }
      assert.equal(command, "update_resource_connection");
      assert.equal(args.id, saved.id);
      assert.equal(args.input.engine, canonical);
      return saved;
    });
    const input = connectionInput(values, saved);
    assert.equal(matchesSavedTarget(input, saved), true);
    assert.equal((await databaseApi.testSaved(saved.id)).ok, true);
    await resourceConnectionApi.update(saved.id, input);
    assert.deepEqual(calls, ["test_saved_database_connection", "update_resource_connection"]);
    clearMocks();
  }
  assert.equal(engineOption("unavailable"), undefined);
});

test("saved-password testing rejects changes to the connection target", () => {
  const saved = {
    host: "db.invalid", port: 5432, serverId: 12, sshTunnel: true,
    username: "fixture", databaseName: "fixture", dbIndex: 0,
  };
  assert.equal(matchesSavedTarget({ ...saved, name: "Renamed" }, saved), true);
  for (const change of [{ host: "elsewhere.invalid" }, { serverId: 13 }, { sshTunnel: false }, { port: 5433 }, { databaseName: "other" }]) {
    assert.equal(matchesSavedTarget({ ...saved, ...change }, saved), false);
  }
});

test("TLS presentation follows the saved config without exposing raw values", () => {
  assert.equal(tlsLabel("{}"), "沿用驱动默认配置");
  assert.equal(tlsLabel('{"enabled":true}'), "已启用，校验证书");
  assert.equal(tlsLabel('{"enabled":true,"verify":false}'), "已启用，未校验证书");
  assert.equal(tlsLabel('{"enabled":false}'), "已关闭");
  assert.equal(tlsLabel("invalid fixture"), "已有配置需检查");
});

test("connection errors distinguish recovery paths and suppress raw provider text", () => {
  const cases = [
    [{ code: "RESOURCE_AUTH_REQUIRED", message: "fixture value" }, "auth"],
    ['{"code":"SSH_CREDENTIAL_REBIND_REQUIRED","message":"fixture value"}', "ssh-auth"],
    [{ code: "RESOURCE_AGENT_UNAVAILABLE", message: "fixture value" }, "agent"],
    [{ code: "RESOURCE_CONNECT_TIMEOUT", message: "fixture value" }, "timeout"],
    ["连接中断 fixture value", "disconnected"],
    ["connection reset by peer fixture value", "disconnected"],
    ["connect ETIMEDOUT fixture value", "timeout"],
    ["[denied] fixture value", "policy"],
    ["list objects failed fixture value", "other"],
  ];
  for (const [error, kind] of cases) {
    const issue = connectionIssue(error, "请重新加载对象");
    assert.equal(issue.kind, kind);
    assert.ok(!issue.text.includes("fixture value"));
  }
  assert.equal(connectionIssue({ code: "RESOURCE_CANCELLED" }, "ignored"), null);
});

test("saved probe IPC keeps legacy CLI and SSH ambiguities separate from explicit causes", async () => {
  for (const [message, kind] of [
    ["数据库命令失败（退出码 1）", "remote-command"],
    ["数据库客户端执行失败（退出码 1），请检查凭据和服务连接", "remote-command"],
    ["读取数据库客户端输出失败", "remote-output"],
    ["psql: FATAL: password authentication failed for user fixture-secret", "auth"],
    ["SSH 握手失败: connection reset by peer fixture-secret", "disconnected"],
    ["SSH 握手失败: socket timeout fixture-secret", "timeout"],
    ["设置 SSH 读取超时失败", "remote-output"],
    ["transport read", "other"],
  ]) {
    mockIPC((command, args) => {
      assert.equal(command, "test_saved_database_connection");
      assert.equal(args.id, 3);
      return { ok: false, message, latencyMs: 42 };
    });
    const issue = connectionIssue(await databaseApi.testSaved(3), "检查服务后重试");
    assert.equal(issue.kind, kind);
    assert.ok(!issue.text.includes("fixture-secret"));
    clearMocks();
  }
});

test("object IPC errors use structured evidence and do not expose provider messages", async () => {
  const cases = [
    [{ code: "INTERNAL", message: "读取数据库客户端输出失败" }, "remote-output"],
    [{ code: "RESOURCE_CONNECT_TIMEOUT", message: "fixture-secret" }, "timeout"],
    [{ code: "SSH_CREDENTIAL_REBIND_REQUIRED", message: "fixture-secret" }, "ssh-auth"],
    [{ code: "RESOURCE_AUTH_REQUIRED", message: "fixture-secret connection reset" }, "auth"],
    [{ code: "RESOURCE_REMOTE_FAILURE", message: "资源连接测试失败" }, "other"],
    [{ code: "RESOURCE_AGENT_UNAVAILABLE", message: "fixture-secret" }, "agent"],
  ];
  for (const [error, kind] of cases) {
    mockIPC((command) => {
      assert.equal(command, "list_database_tables");
      throw error;
    });
    await assert.rejects(databaseApi.listTables(3, "fixture"), (failure) => {
      const issue = connectionIssue(failure, "重新加载");
      assert.equal(issue.kind, kind);
      assert.ok(!issue.text.includes("fixture-secret"));
      if (kind === "agent") {
        assert.match(issue.text, /新建/);
        assert.doesNotMatch(issue.text, /离线驱动包/);
      }
      return true;
    });
    clearMocks();
  }
});

test("remote failure codes survive both probe contracts and legacy object IPC", async () => {
  const cases = [
    ["RESOURCE_AUTH_REQUIRED", "auth"],
    ["RESOURCE_CONNECTION_INTERRUPTED", "disconnected"],
    ["RESOURCE_CONNECT_TIMEOUT", "timeout"],
    ["RESOURCE_CLI_UNKNOWN", "remote-command"],
    ["RESOURCE_SSH_UNKNOWN", "remote-output"],
  ];
  for (const [code, kind] of cases) {
    // A known code remains authoritative even if its accompanying message resembles another failure.
    const message = "fixture-token password authentication failed";
    mockIPC((command) => {
      switch (command) {
        case "test_saved_database_connection": return { ok: false, message, latencyMs: 42, errorCode: code };
        case "test_resource_connection":
        case "list_database_tables": throw { code, message };
        default: assert.fail(command);
      }
    });
    const verify = (failure) => {
      const issue = connectionIssue(failure, "fixture fallback");
      assert.equal(issue.kind, kind);
      assert.ok(!issue.text.includes("fixture-token"));
      return true;
    };
    verify(await databaseApi.testSaved(3));
    await assert.rejects(resourceConnectionApi.test({ kind: "saved", id: 3 }), verify);
    await assert.rejects(databaseApi.listTables(3, "fixture"), verify);
    clearMocks();
  }
});

test("favorites, recent ordering and production lists use saved IDs", () => {
  const items = [
    { id: "1", isProdProtect: false },
    { id: "2", isProdProtect: true },
    { id: "3", isProdProtect: false, prodDbList: "0" },
  ];
  const favorites = ["2", "99"];
  const recent = ["3", "99", "1"];
  assert.deepEqual(filterConnections(items, "favorite", favorites, recent).map(({ id }) => id), ["2"]);
  assert.deepEqual(filterConnections(items, "recent", favorites, recent).map(({ id }) => id), ["3", "1"]);
  assert.deepEqual(filterConnections(items, "production", favorites, recent).map(({ id }) => id), ["2", "3"]);
});
