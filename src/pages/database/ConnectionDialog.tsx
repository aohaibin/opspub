import { useRef, useState } from "react";
import { Button, Form, Input, InputNumber, Modal, Select, Switch } from "antd";
import { Database, Wifi } from "lucide-react";
import { open as openFile } from "@tauri-apps/plugin-dialog";
import { databaseApi, type DatabaseConnection, type ResourceCategory } from "@/lib/api/database";
import { resourceConnectionApi } from "@/lib/api/resource-connection";
import type { ResourceConnectionInput } from "@/types";
import { CONNECTION_ENGINES, connectionDefaults, connectionEditFields, connectionInput, connectionIssue, engineOption, matchesSavedTarget, tlsLabel } from "./connection-model";
import type { ConnectionFields } from "./connection-model";

const categories = [
  { label: "SQL 数据库", value: "sql" },
  { label: "键值数据库", value: "key-value" },
  { label: "文档数据库", value: "document" },
  { label: "搜索引擎", value: "search" },
  { label: "对象存储", value: "object-storage" },
];
const aiTiers = [
  { label: "跟随服务器档位（默认）", value: "default" },
  { label: "只读分析", value: "readonly" },
  { label: "受限写入", value: "restricted" },
  { label: "完全信任", value: "full" },
];

interface Props {
  editing?: DatabaseConnection;
  preset: string;
  defaultServerId?: number;
  servers: Array<{ id: number; alias: string; hostname: string; port: number }>;
  onCancel: () => void;
  onSaved: (connection: DatabaseConnection) => void;
}

export default function ConnectionDialog({ editing, preset, defaultServerId, servers, onCancel, onSaved }: Props) {
  const [form] = Form.useForm<ConnectionFields>();
  const [initial] = useState(() => editing ? connectionEditFields(editing)
    : { ...connectionDefaults(preset, defaultServerId), aiTier: "default" });
  const category = Form.useWatch("category", form) ?? initial.category;
  const engine = Form.useWatch("engine", form) ?? initial.engine;
  const local = engine === "sqlite";
  const redis = engine === "redis";
  const minio = engine === "minio";
  const dm = engine === "dm";
  const legacyDmCli = dm && Boolean(editing && (editing.driver === "disql" || editing.connectionMode === "remote-cli"));
  const serverId = Form.useWatch("serverId", form) ?? initial.serverId;
  const knownEngine = engineOption(engine ?? "");
  const [busy, setBusy] = useState<"test" | "save" | null>(null);
  const [feedback, setFeedback] = useState<{ text: string; ok: boolean } | null>(null);
  const operation = useRef(false);
  const saveAttempt = useRef<{ id: string; payload: string } | null>(null);
  const serverOptions = local ? [{ label: "本机 / 本地文件", value: 0 }] : [
    ...(minio ? [{ label: "本机 / 直连", value: 0 }] : []),
    ...servers.map(({ id, alias, hostname, port }) => ({ label: `${alias} · ${hostname}:${port}`, value: id })),
    ...(editing && !(minio && editing.serverId === 0) && !servers.some(({ id }) => id === editing.serverId)
      ? [{ label: editing.serverId === 0 ? "本机" : `服务器 #${editing.serverId}（不可用）`, value: editing.serverId }]
      : []),
  ];

  const changeEngine = (next: string) => {
    // 切换目标时清空引擎专用字段和临时密码，防止带到另一个数据库。
    form.setFieldsValue({
      databaseName: undefined,
      prodDatabases: undefined,
      prodDbList: undefined,
      password: undefined,
      minioTlsEnabled: next === "minio" ? true : undefined,
      ...connectionDefaults(next, form.getFieldValue("serverId") || defaultServerId),
    });
    setFeedback(null);
  };

  const submit = async (action: "test" | "save") => {
    if (operation.current) return;
    operation.current = true;
    setBusy(action);
    setFeedback(null);
    try {
      const values = await form.validateFields();
      const input: ResourceConnectionInput = connectionInput(values, editing);
      if (action === "test") {
        const useSaved = editing && !input.password && !local;
        if (useSaved && !matchesSavedTarget(input, editing)) {
          setFeedback({ ok: false, text: "连接目标已修改。请输入密码以测试草稿，或保存后测试新配置。" });
          return;
        }
        // 仅对原目标使用已存密码。显式输入密码时，旧草稿接口可以沿用已保存的 TLS。
        const result = useSaved
          ? await databaseApi.testSaved(editing.id)
          : await databaseApi.testDraft({ ...input, connectionId: editing?.id });
        if (!result.ok) throw result;
        setFeedback({
          ok: true,
          text: result.latencyMs == null ? "连接测试成功" : `连接测试成功（${result.latencyMs} ms）`,
        });
        return;
      }
      if (editing) {
        onSaved(await resourceConnectionApi.update(editing.id, input));
        return;
      }
      // 在同一弹窗重试相同表单时复用请求 ID，避免响应丢失后重复创建。
      const payload = JSON.stringify(input);
      if (saveAttempt.current?.payload !== payload) saveAttempt.current = { id: crypto.randomUUID(), payload };
      onSaved(await resourceConnectionApi.save(input, saveAttempt.current.id));
    } catch (error) {
      if (error && typeof error === "object" && "errorFields" in error) {
        setFeedback({ ok: false, text: "请检查表单中的必填项和字段格式。" });
      } else {
        const issue = connectionIssue(error, action === "save" ? "保存失败。请检查配置后重试。" : "连接测试失败。请检查连接参数和目标服务后重试。", editing?.connectionMode === "agent");
        if (issue) setFeedback({ ok: false, text: issue.text });
      }
    } finally {
      operation.current = false;
      setBusy(null);
    }
  };

  const browseFile = async () => {
    try {
      const path = await openFile({ multiple: false, directory: false });
      if (typeof path === "string") form.setFieldValue("path", path);
    } catch {
      setFeedback({ ok: false, text: "无法打开文件选择器。请手动输入数据库文件路径。" });
    }
  };

  return (
    <Modal
      open centered width={540} mask={{ closable: false }} footer={null}
      onCancel={() => { if (!operation.current) onCancel(); }}
      closable={!busy}
      title={<div className="flex items-center gap-2"><Database size={16} />{editing ? "编辑数据库连接" : "新建数据库连接"}</div>}
      styles={{ body: { maxHeight: "calc(100dvh - 116px)", overflow: "hidden", display: "flex", flexDirection: "column" } }}
    >
      <Form form={form} initialValues={initial} layout="vertical" size="small" disabled={Boolean(busy)}
        className="flex min-h-0 flex-col" onValuesChange={() => setFeedback(null)}
        onFinish={() => void submit("save")}
      >
        <div className="min-h-0 overflow-y-auto px-1 pb-1">
          <Form.Item name="name" label="连接名称" rules={[{ required: true, whitespace: true, message: "请输入连接名称" }]}>
            <Input autoComplete="off" />
          </Form.Item>
          <div className="grid grid-cols-2 gap-x-3">
            <Form.Item name="category" label="资源类别">
              <Select disabled={Boolean(editing)} options={categories}
                onChange={(next: ResourceCategory) => {
                  const first = CONNECTION_ENGINES.find(({ category }) => category === next);
                  if (first) changeEngine(first.value);
                }}
              />
            </Form.Item>
            <Form.Item name="engine" label="引擎">
              <Select disabled={Boolean(editing)} onChange={changeEngine} options={knownEngine || !editing
                ? CONNECTION_ENGINES.filter((option) => option.category === category).map(({ value, label }) => ({ value, label }))
                : [{ value: editing.engine, label: editing.engine }]} />
            </Form.Item>
          </div>
          {engine === "tidb" && (
            <div className="-mt-2 mb-2 text-xs text-[var(--text-secondary)]" role="status">
              TiDB 使用 MySQL 协议连接，当前能力为只读查询、结构浏览和 CSV/SQL 导出。
            </div>
          )}
          {engine === "dm" && (
            <div className="-mt-2 mb-2 text-xs text-[var(--text-secondary)]" role="status">
              {legacyDmCli
                ? "旧版达梦 disql/SSH 连接仅保留记录。连接测试、查询和对象操作已禁用，保存编辑会保留原驱动与凭据。"
                : editing && (editing.driver !== "dm-agent-unavailable" || editing.connectionMode !== "agent")
                  ? "达梦记录包含未知驱动或连接模式。为安全起见，数据库操作已禁用，编辑仅保留记录信息。"
                  : "达梦受控 Agent/helper 尚未接入。当前仅支持保存和查看连接记录，测试、查询及对象操作均不可用，也不会回退到 SSH/disql。"}
            </div>
          )}
          <Form.Item name="serverId" label="归属" rules={local ? [] : [{ required: true, message: "请选择归属服务器" }]}>
            <Select disabled={local || Boolean(editing)} options={serverOptions}
              onChange={(id) => { if (minio && id === 0) form.setFieldValue("sshTunnel", false); }} />
          </Form.Item>
          {local ? (
            <div className="flex items-start gap-2">
              <Form.Item className="min-w-0 flex-1" name="path" label="SQLite 文件路径"
                rules={[{ required: true, whitespace: true, message: "请选择或输入 SQLite 文件路径" }]}>
                <Input />
              </Form.Item>
              <Button className="mt-6" onClick={() => void browseFile()}>浏览</Button>
            </div>
          ) : (
            <>
              <div className="grid grid-cols-[minmax(0,2fr)_minmax(0,1fr)] gap-x-3">
                <Form.Item name="host" label="主机" rules={[{ required: true, whitespace: true, message: "请输入数据库主机" }]}>
                  <Input />
                </Form.Item>
                <Form.Item name="port" label="端口" rules={[{ required: true, type: "integer", min: 1, max: 65535, message: "请输入 1–65535 的整数" }]}>
                  <InputNumber className="w-full" min={1} max={65535} />
                </Form.Item>
              </div>
              <div className="grid grid-cols-2 gap-x-3">
                {redis ? (
                  <Form.Item name="dbIndex" label="数据库编号" rules={[{ type: "integer", min: 0, message: "请输入非负整数" }]}>
                    <InputNumber className="w-full" min={0} precision={0} />
                  </Form.Item>
                ) : (
                  <Form.Item name="username" label={minio ? "Access Key" : "用户名"}><Input autoComplete="off" /></Form.Item>
                )}
                <Form.Item name="password" label={minio ? "Secret Key" : "密码"} extra={editing ? "留空沿用已保存的凭据" : undefined}>
                  <Input.Password autoComplete="new-password" />
                </Form.Item>
              </div>
              {!redis && (
                <Form.Item name="databaseName" label={minio ? "S3 区域" : engine === "oracle" ? "服务名" : "数据库名"}
                  rules={engine === "oracle" ? [{ required: true, whitespace: true, message: "请输入 Oracle 服务名" }] : []}>
                  <Input placeholder={minio ? "us-east-1" : engine === "oracle" ? "ORCLPDB1" : engine === "mongodb" ? "admin" : undefined} />
                </Form.Item>
              )}
              <div className="grid grid-cols-2 gap-x-3">
            <Form.Item name="sshTunnel" label="SSH 隧道" valuePropName="checked"><Switch disabled={dm || (minio && serverId === 0)} /></Form.Item>
                {minio ? (
                  <Form.Item name="minioTlsEnabled" label="协议">
                    <Select options={[{ label: "HTTPS", value: true }, { label: "HTTP", value: false }]} />
                  </Form.Item>
                ) : (
                  <Form.Item label="TLS"><span className="text-xs text-[var(--text-secondary)]">{tlsLabel(editing?.tlsConfig)}</span></Form.Item>
                )}
              </div>
            </>
          )}
          <div className="grid grid-cols-2 gap-x-3">
            <Form.Item name="isProdProtect" label="生产保护" valuePropName="checked"><Switch /></Form.Item>
            <Form.Item name="aiTier" label="AI 策略档位"><Select options={aiTiers} /></Form.Item>
          </div>
          {!local && (
            <Form.Item name={redis ? "prodDbList" : "prodDatabases"} label={redis ? "受保护的数据库编号" : "受保护的数据库"}>
              <Input placeholder={redis ? "如 0, 2, 5" : "多个库名用逗号分隔"} />
            </Form.Item>
          )}
        </div>
        <div className="shrink-0 border-t border-[var(--border)] pt-3">
          {feedback && <p role={feedback.ok ? "status" : "alert"} className={`mb-2 break-words text-xs ${feedback.ok ? "text-[var(--text-primary)]" : "text-[var(--danger)]"}`}>{feedback.text}</p>}
          <div className="flex flex-wrap justify-end gap-2">
            <Button disabled={Boolean(busy)} onClick={onCancel}>取消</Button>
            <Button icon={<Wifi size={14} />} loading={busy === "test"} disabled={busy === "save" || !knownEngine || dm}
              onClick={() => void submit("test")}>测试连接</Button>
            <Button type="primary" htmlType="submit" loading={busy === "save"} disabled={busy === "test" || !knownEngine}>保存</Button>
          </div>
        </div>
      </Form>
    </Modal>
  );
}
