import { useEffect, useState } from "react";
import { Alert, Form, Input, Modal, Radio, Select } from "antd";
import type { Server } from "@/types/server";
import type {
  McpTokenCreated,
  McpTokenInput,
  McpTokenScopeServer,
  McpTokenServerSelection,
  McpToolDefinition,
} from "@/types/mcp";
import { mcpApi } from "@/lib/api/mcp";
import { serverApi } from "@/lib/api/server";
import { getErrorCode, getErrorMessage } from "@/lib/api/client";
import { CLIENTS, modalStyles } from "@/pages/mcp/shared";

interface Values {
  name: string;
  client: string;
  serverMode: "selected" | "all";
  serverIds: number[];
  toolMode: "readonly" | "selected";
  tools: string[];
  expiry: string;
  expiresAt?: string;
}

const isSshAsset = (server: Server) =>
  server.protocol === "ssh" && server.id > 0;

const serverLabel = (server: McpTokenScopeServer) =>
  `${server.alias} · ${server.username}@${server.hostname} · 端口 ${server.port} · #${server.id}`;

export function TokenCreateModal({
  open,
  client,
  servers,
  onServersRefreshed,
  tools,
  onClose,
  onCreated,
}: {
  open: boolean;
  client: string;
  servers: Server[];
  onServersRefreshed: (servers: Server[]) => void;
  tools: McpToolDefinition[];
  onClose: () => void;
  onCreated: (created: McpTokenCreated) => void;
}) {
  const [form] = Form.useForm<Values>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [review, setReview] = useState<{
    input: McpTokenInput;
    servers: McpTokenScopeServer[];
  } | null>(null);
  const serverMode = Form.useWatch("serverMode", form);
  const toolMode = Form.useWatch("toolMode", form);
  const expiry = Form.useWatch("expiry", form);
  const sshServers = servers.filter(isSshAsset);
  useEffect(() => {
    if (open) {
      form.resetFields();
      form.setFieldsValue({ client });
      setReview(null);
      setError("");
    }
  }, [open, client, form]);
  const refreshChoices = async () => {
    try {
      onServersRefreshed(await serverApi.list());
    } catch {
      // 保留签发失败原因，页面原有的列表刷新仍可重试。
    }
  };
  const prepareReview = async () => {
    if (busy) return;
    setError("");
    let values: Values;
    try {
      values = await form.validateFields();
    } catch {
      return;
    }
    setBusy(true);
    try {
      const [first, ...remaining] = values.serverIds ?? [];
      let scope: McpTokenServerSelection;
      if (values.serverMode === "all") {
        scope = { allCurrentSsh: true };
      } else {
        if (first === undefined)
          throw new Error("请至少选择一台 SSH 服务器");
        scope = { serverIds: [first, ...remaining] };
      }

      let expiresAt: string | null = null;
      if (values.expiry !== "never") {
        const date =
          values.expiry === "custom"
            ? new Date(values.expiresAt ?? "")
            : new Date(Date.now() + Number(values.expiry) * 86_400_000);
        if (!Number.isFinite(date.getTime()) || date.getTime() <= Date.now())
          throw new Error("请选择晚于当前时间的有效期");
        const pad = (n: number) => String(n).padStart(2, "0");
        // 后端使用本地时间，不能用 UTC ISO 字符串偷偷改变令牌到期时刻。
        expiresAt = `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
      }
      const preview = await mcpApi.previewTokenScope(scope);
      if (preview.servers.some((server) => !Number.isSafeInteger(server.id)))
        throw new Error("授权范围包含无法确认 ID 的 SSH 服务器，请检查资产列表");
      setReview({
        input: {
          name: values.name.trim(),
          client: values.client,
          ...scope,
          scopeConfirmation: preview.scopeConfirmation,
          toolScope:
            values.toolMode === "readonly" ? "readonly" : values.tools.join(","),
          expiresAt,
        },
        servers: preview.servers,
      });
    } catch (e) {
      setError(getErrorMessage(e));
      if (getErrorCode(e) === "INVALID_INPUT") await refreshChoices();
    } finally {
      setBusy(false);
    }
  };
  const confirm = async () => {
    if (!review || busy) return;
    setBusy(true);
    setError("");
    try {
      onCreated(await mcpApi.createToken(review.input));
    } catch (e) {
      setError(getErrorMessage(e));
      if (getErrorCode(e) === "INVALID_INPUT") {
        setReview(null);
        await refreshChoices();
      }
    } finally {
      setBusy(false);
    }
  };
  return (
    <Modal
      title={review ? "确认 SSH 授权范围" : "新建 Scoped Token"}
      open={open}
      centered
      width={620}
      maskClosable={false}
      styles={modalStyles}
      rootClassName="mcp-modal"
      onCancel={
        busy
          ? undefined
          : review
            ? () => {
                setReview(null);
                setError("");
              }
            : onClose
      }
      closable={!busy}
      keyboard={!busy}
      onOk={() => void (review ? confirm() : prepareReview())}
      confirmLoading={busy}
      okText={review ? "确认签发" : "核对授权范围"}
      cancelText={review ? "返回修改" : "取消"}
      cancelButtonProps={{ disabled: busy }}
    >
      <p className="mcp-muted">
        为客户端分配可访问的服务器和工具；所有调用仍受 AI
        开关、服务器策略与审批限制。
      </p>
      {error && (
        <Alert showIcon type="error" title={error} className="mcp-form-error" />
      )}
      {review && (
        <div className="mcp-scope-summary">
          <strong>
            {review.input.allCurrentSsh
              ? "全部当前 SSH 服务器"
              : "指定 SSH 服务器"} · {review.servers.length} 台
          </strong>
          {review.servers.map((server) => (
            <span key={server.id}>{serverLabel(server)}</span>
          ))}
        </div>
      )}
      <Form
        hidden={!!review}
        form={form}
        layout="vertical"
        disabled={busy}
        initialValues={{
          name: "",
          client,
          serverMode: "selected",
          serverIds: [],
          toolMode: "readonly",
          tools: [],
          expiry: "30",
        }}
      >
        <div className="mcp-form-grid">
          <Form.Item
            name="name"
            label="令牌名称"
            rules={[
              { required: true, whitespace: true, message: "请输入令牌名称" },
            ]}
          >
            <Input maxLength={80} placeholder="例如：日常巡检助手" />
          </Form.Item>
          <Form.Item
            name="client"
            label="使用客户端"
            rules={[{ required: true }]}
          >
            <Select
              options={[
                ...CLIENTS.map((c) => ({ value: c.key, label: c.name })),
                { value: "custom", label: "自定义 / 多客户端" },
              ]}
            />
          </Form.Item>
        </div>
        <Form.Item name="serverMode" label="授权服务器">
          <Radio.Group
            options={[
              { value: "selected", label: "指定服务器" },
              { value: "all", label: "全部当前 SSH 服务器" },
            ]}
          />
        </Form.Item>
        {serverMode === "selected" && (
          <Form.Item
            name="serverIds"
            rules={[
              {
                required: true,
                type: "array",
                min: 1,
                message: "请至少选择一台 SSH 服务器",
              },
            ]}
          >
            <Select
              mode="multiple"
              optionFilterProp="label"
              placeholder="搜索并选择服务器"
              aria-label="选择 SSH 服务器"
              notFoundContent="当前没有匹配的 SSH 服务器"
              options={sshServers.map((s) => ({
                value: s.id,
                label: serverLabel(s),
                disabled: !Number.isSafeInteger(s.id),
              }))}
            />
          </Form.Item>
        )}
        {serverMode === "all" && (
          <Alert
            type="info"
            showIcon
            title="范围在签发时确定。后续新增的 SSH 服务器需要重新授权。"
            className="mcp-form-error"
          />
        )}
        <Form.Item name="toolMode" label="可用工具">
          <Radio.Group
            options={[
              { value: "readonly", label: "全部只读工具" },
              { value: "selected", label: "指定工具" },
            ]}
          />
        </Form.Item>
        {toolMode === "selected" && (
          <Form.Item
            name="tools"
            rules={[
              {
                required: true,
                type: "array",
                min: 1,
                message: "请至少选择一个工具",
              },
            ]}
          >
            <Select
              mode="multiple"
              optionFilterProp="label"
              placeholder="选择此客户端需要的工具"
              options={tools.map((t) => ({
                value: t.name,
                label: `${t.name} · ${t.description}`,
              }))}
            />
          </Form.Item>
        )}
        <div className="mcp-caption mcp-form-error">
          当前开放 {tools.length} 个只读工具，远程探针支持 Linux
          SSH；暂不提供任意命令执行。
        </div>
        <Form.Item name="expiry" label="令牌有效期">
          <Select
            options={[
              { value: "7", label: "7 天" },
              { value: "30", label: "30 天（推荐）" },
              { value: "90", label: "90 天" },
              { value: "never", label: "永久有效" },
              { value: "custom", label: "自定义到期时间" },
            ]}
          />
        </Form.Item>
        {expiry === "custom" && (
          <Form.Item
            name="expiresAt"
            label="到期时间（本地时间）"
            rules={[{ required: true, message: "请选择到期时间" }]}
          >
            <Input type="datetime-local" />
          </Form.Item>
        )}
      </Form>
    </Modal>
  );
}
