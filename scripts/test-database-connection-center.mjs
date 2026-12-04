import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { afterEach, test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { databaseApi } from "../src/lib/api/database.ts";
import { resourceConnectionApi } from "../src/lib/api/resource-connection.ts";
import {
  CONNECTION_ENGINES,
  connectionDefaults,
  connectionEditFields,
  connectionInput,
  connectionIssue,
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
    mysql: 3306, mariadb: 3306, postgresql: 5432, sqlite: 0, oracle: 1521,
    elasticsearch: 9200, opensearch: 9200, minio: 9000,
    sqlserver: 1433, clickhouse: 8123, redis: 6379, mongodb: 27017,
  });
  assert.equal(connectionDefaults("mssql", 12).engine, "sqlserver");
  assert.equal(connectionDefaults("Redis", 12).category, "key-value");
  assert.equal(connectionDefaults("MongoDB", 12).category, "document");
  assert.equal(connectionDefaults("Elasticsearch", 12).category, "search");
  assert.equal(connectionDefaults("OpenSearch", 12).port, 9200);
  assert.equal(connectionDefaults("SQLite", 12).serverId, 0);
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
