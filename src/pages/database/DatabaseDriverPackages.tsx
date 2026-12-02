import { useEffect, useState } from "react";
import { Alert, Button, Checkbox, Empty, Form, Input, List, Modal, Space, Tag, Typography } from "antd";
import { getErrorMessage } from "@/lib/api/client";
import { databaseDriverApi, type DriverFileSelection, type DriverVersionInfo, type DriverVersionKey } from "@/lib/api/databaseDriver";

interface ImportFields extends DriverVersionKey {
  authorized: boolean;
  trustedDigestConfirmed: boolean;
}

const fileStatus: Record<DriverVersionInfo["fileState"], string> = {
  present: "文件存在",
  missing: "文件缺失",
  invalid: "文件异常",
  unreadable: "文件不可读",
};

export default function DatabaseDriverPackages() {
  const [form] = Form.useForm<ImportFields>();
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [selection, setSelection] = useState<DriverFileSelection | null>(null);
  const [versions, setVersions] = useState<DriverVersionInfo[]>([]);
  const [target, setTarget] = useState<DriverVersionInfo | null>(null);

  useEffect(() => () => { void databaseDriverApi.clearFile().catch(() => undefined); }, []);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await action();
    } catch (cause) {
      setError(getErrorMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  async function refresh() {
    setVersions(await databaseDriverApi.list());
  }

  function close() {
    void run(async () => {
      await databaseDriverApi.clearFile();
      setOpen(false);
      setSelection(null);
      setTarget(null);
      setVersions([]);
      form.resetFields();
    });
  }

  function chooseFile() {
    setSelection(null);
    form.setFieldsValue({ authorized: false, trustedDigestConfirmed: false });
    void run(async () => setSelection(await databaseDriverApi.chooseFile()));
  }

  function importFile({ authorized, trustedDigestConfirmed, ...key }: ImportFields) {
    if (!selection) return;
    const { ticket } = selection;
    setSelection(null);
    form.setFieldsValue({ authorized: false, trustedDigestConfirmed: false });
    void run(async () => {
      await databaseDriverApi.import({ package: key, ticket, authorized, trustedDigestConfirmed });
      form.resetFields();
      setNotice("已登记驱动包。可在清单中激活此版本。");
      await refresh();
    });
  }

  function selectVersion() {
    if (!target) return;
    void run(async () => {
      if (target.wasActivated) {
        await databaseDriverApi.rollback(target.package, true);
      } else {
        await databaseDriverApi.activate(target.package, true);
      }
      setNotice(`当前活动版本为 ${target.package.driverId} ${target.package.version}。`);
      setTarget(null);
      await refresh();
    });
  }

  return (
    <>
      <Button size="small" disabled={busy} onClick={() => { setOpen(true); void run(refresh); }}>离线驱动包</Button>
      <Modal
        title="离线驱动包"
        open={open}
        onCancel={close}
        closable={!busy}
        keyboard={!busy}
        mask={{ closable: false }}
        footer={null}
        width={720}
      >
        <div className="max-h-[65vh] overflow-y-auto pr-2">
          <Space orientation="vertical" size="middle" className="w-full">
            <Alert
              type="info"
              showIcon
              title="请从可信发布渠道另行取得预期 SHA-256"
              description="SHA-256 只能证明所选文件与预期摘要一致，无法验证发布者身份。每次提交导入后需重新选择文件。激活只更新活动版本记录。"
            />
            {notice && <Alert type="success" title={notice} showIcon />}
            {error && <Alert type="error" title={error} showIcon />}
            <Form
              form={form}
              layout="vertical"
              disabled={busy}
              onFinish={importFile}
              onValuesChange={(changed) => {
                if ("sha256" in changed || "driverId" in changed || "version" in changed) {
                  form.setFieldsValue({ authorized: false, trustedDigestConfirmed: false });
                }
              }}
            >
              <Space wrap className="mb-4">
                <Button onClick={chooseFile}>选择文件</Button>
                {selection && <Typography.Text>{selection.name}</Typography.Text>}
              </Space>
              <div className="grid grid-cols-2 gap-3">
                <Form.Item name="driverId" label="驱动标识" rules={[{ required: true, pattern: /^[a-z0-9][a-z0-9_-]{0,63}$/, message: "使用小写字母、数字、下划线或连字符" }]}>
                  <Input maxLength={64} placeholder="例如 example-jdbc" />
                </Form.Item>
                <Form.Item name="version" label="版本" rules={[{ required: true, pattern: /^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$/, message: "请输入以字母或数字开头的版本" }]}>
                  <Input maxLength={64} />
                </Form.Item>
              </div>
              <Form.Item name="sha256" label="预期 SHA-256" rules={[{ required: true, pattern: /^[a-fA-F0-9]{64}$/, message: "请输入 64 位十六进制摘要" }]}>
                <Input maxLength={64} spellCheck={false} className="font-mono" />
              </Form.Item>
              <Form.Item name="trustedDigestConfirmed" valuePropName="checked" rules={[{ validator: (_, checked) => checked === true ? Promise.resolve() : Promise.reject(new Error("请确认摘要来源")) }]}>
                <Checkbox>我已从可信发布渠道独立获取预期摘要</Checkbox>
              </Form.Item>
              <Form.Item name="authorized" valuePropName="checked" rules={[{ validator: (_, checked) => checked === true ? Promise.resolve() : Promise.reject(new Error("请明确授权本次导入")) }]}>
                <Checkbox>我授权导入所选文件并登记此驱动版本</Checkbox>
              </Form.Item>
              <Button htmlType="submit" type="primary" disabled={busy || !selection}>校验并导入</Button>
            </Form>
            <div className="flex items-center justify-between">
              <Typography.Text strong>已登记版本</Typography.Text>
              <Button size="small" loading={busy} onClick={() => void run(refresh)}>刷新</Button>
            </div>
            {target && (
              <Alert
                type="warning"
                title={`确认${target.wasActivated ? "回滚到" : "激活"} ${target.package.driverId} ${target.package.version}？`}
                action={<Space>
                  <Button size="small" disabled={busy} onClick={() => setTarget(null)}>取消</Button>
                  <Button size="small" type="primary" loading={busy} onClick={selectVersion}>确认</Button>
                </Space>}
              />
            )}
            <List
              dataSource={versions}
              locale={{ emptyText: <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description="暂无已登记驱动包" /> }}
              renderItem={(item) => (
                <List.Item
                  key={`${item.package.driverId}/${item.package.version}`}
                  actions={item.active ? undefined : [
                    <Button key="select" size="small" disabled={busy || target !== null || item.fileState !== "present"} onClick={() => setTarget(item)}>
                      {item.wasActivated ? "回滚到此版本" : "激活"}
                    </Button>,
                  ]}
                >
                  <div className="min-w-0">
                    <Space wrap>
                      <Typography.Text strong>{item.package.driverId} {item.package.version}</Typography.Text>
                      {item.active && <Tag color="success">活动版本</Tag>}
                      {item.authorized && <Tag>已授权</Tag>}
                      <Typography.Text type={item.fileState === "present" ? "secondary" : "danger"}>{fileStatus[item.fileState]}</Typography.Text>
                    </Space>
                    <Typography.Text type="secondary" className="block break-all font-mono text-xs" copyable>{item.package.sha256}</Typography.Text>
                  </div>
                </List.Item>
              )}
            />
          </Space>
        </div>
      </Modal>
    </>
  );
}
