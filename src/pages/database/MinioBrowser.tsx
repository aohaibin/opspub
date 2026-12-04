import { useRef, useState } from "react";
import { Alert, Button, Descriptions, Input, Modal, Select, Table } from "antd";
import { ChevronLeft, ChevronRight, Download, Info, RefreshCw } from "lucide-react";
import { getErrorMessage } from "@/lib/api/client";
import {
  databaseApi, type DatabaseConnection, type MinioBucket, type MinioObject,
  type MinioObjectMetadata, type MinioObjectPage,
} from "@/lib/api/database";

const DOWNLOAD_LIMIT = 128 * 1024 * 1024;
const number = new Intl.NumberFormat("zh-CN");

export default function MinioBrowser({ connection }: { connection: DatabaseConnection }) {
  const { capabilities } = connection;
  const [buckets, setBuckets] = useState<MinioBucket[]>([]);
  const [bucket, setBucket] = useState("");
  const [pages, setPages] = useState<MinioObjectPage[]>([]);
  const [pageIndex, setPageIndex] = useState(0);
  const [prefixDraft, setPrefixDraft] = useState("");
  const [prefix, setPrefix] = useState("");
  const page = pages[pageIndex];
  const [metadata, setMetadata] = useState<MinioObjectMetadata | null>(null);
  const [operation, setOperation] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const pending = useRef(false);
  const canListBuckets = capabilities.executeRead && capabilities.listNamespaces;
  const canListObjects = capabilities.executeRead && capabilities.listObjects;

  const run = async (label: string, action: () => Promise<void>) => {
    if (pending.current) return;
    pending.current = true;
    setOperation(label);
    setError("");
    setNotice("");
    try {
      await action();
    } catch (cause) {
      setError(getErrorMessage(cause));
    } finally {
      pending.current = false;
      setOperation("");
    }
  };

  const resetPages = async (selected: string, nextPrefix: string) => {
    setBucket(selected);
    setPrefix(nextPrefix);
    setPages([]);
    setPageIndex(0);
    if (selected && canListObjects) {
      const first = await databaseApi.minioObjects(connection.id, selected, null, 100, nextPrefix);
      setPages([first]);
    }
  };

  const nextPage = () => {
    if (pageIndex + 1 < pages.length) {
      setPageIndex(pageIndex + 1);
    } else if (page?.nextCursor) {
      const cursor = page.nextCursor;
      void run("objects", async () => {
        const next = await databaseApi.minioObjects(connection.id, bucket, cursor, 100, prefix);
        setPages([...pages, next]);
        setPageIndex(pages.length);
      });
    }
  };

  const refreshBuckets = () => run("buckets", async () => {
    const catalog = await databaseApi.minioBuckets(connection.id);
    setBuckets(catalog);
    const selected = catalog.some((item) => item.name === bucket) ? bucket : catalog[0]?.name ?? "";
    await resetPages(selected, prefixDraft);
    if (!selected) setNotice("没有可访问的 Bucket");
  });

  const selectBucket = (selected: string) => run("objects", () => resetPages(selected, prefixDraft));

  const inspectObject = (key: string) => run("metadata", async () => {
    setMetadata(await databaseApi.minioObjectMetadata(connection.id, bucket, key));
  });

  const downloadObject = (key: string) => run("download", async () => {
    const result = await databaseApi.downloadMinioObject(connection.id, bucket, key);
    if (result) setNotice(`已下载 ${number.format(result.bytesWritten)} 字节`);
  });

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 p-3">
      <div className="flex flex-wrap items-center gap-2">
        <Button size="small" icon={<RefreshCw size={14} />} loading={operation === "buckets"}
          disabled={!canListBuckets || Boolean(operation)} onClick={() => void refreshBuckets()}>读取 Bucket</Button>
        <Select size="small" aria-label="Bucket" placeholder="选择 Bucket" value={bucket || undefined}
          className="min-w-40 max-w-full" disabled={!canListObjects || !buckets.length || Boolean(operation)}
          showSearch options={buckets.map(({ name }) => ({ label: name, value: name }))}
          onChange={(selected) => void selectBucket(selected)} />
        <Button size="small" title="刷新对象" aria-label="刷新对象" icon={<RefreshCw size={14} />}
          disabled={!bucket || !canListObjects || Boolean(operation)} onClick={() => void selectBucket(bucket)} />
        <Input.Search size="small" aria-label="对象键前缀" placeholder="对象键前缀" maxLength={1024} allowClear
          style={{ width: 180 }} value={prefixDraft} disabled={!bucket || !canListObjects || Boolean(operation)}
          onChange={(event) => setPrefixDraft(event.target.value)}
          onSearch={(value) => void run("objects", () => resetPages(bucket, value))} />
        <div className="ml-auto flex items-center gap-2 text-xs">
          <Button size="small" title="上一页" aria-label="上一页" icon={<ChevronLeft size={14} />}
            disabled={pageIndex === 0 || Boolean(operation)}
            onClick={() => setPageIndex(pageIndex - 1)} />
          <span className="tabular-nums">第 {pageIndex + 1} 页</span>
          <Button size="small" title="下一页" aria-label="下一页" icon={<ChevronRight size={14} />}
            disabled={(!page?.nextCursor && pageIndex + 1 >= pages.length) || Boolean(operation)}
            onClick={nextPage} />
        </div>
      </div>
      {error && <Alert type="error" showIcon title={error} />}
      {notice && <Alert type="info" showIcon title={notice} />}
      {page?.truncated && <Alert type="warning" showIcon title="对象列表已截断，可使用更具体的前缀重新浏览" />}
      <div className="min-h-0 flex-1 overflow-auto select-text">
        <Table<MinioObject> size="small" rowKey="key" tableLayout="fixed"
          loading={operation === "objects" || operation === "buckets"}
          dataSource={page?.items ?? []} pagination={false}
          locale={{ emptyText: page ? "此页没有对象" : "暂无对象" }}
          columns={[
            { title: "对象键", dataIndex: "key", ellipsis: true },
            { title: "字节数", dataIndex: "size", width: 120, align: "right", render: (size: number) => number.format(size) },
            { title: "修改时间", dataIndex: "lastModified", width: 180, ellipsis: true, responsive: ["lg"] },
            { title: "操作", key: "actions", width: 84, render: (_, object) => (
              <div className="flex gap-0.5">
                <Button type="text" size="small" title="对象元数据" aria-label={`查看 ${object.key} 的元数据`}
                  icon={<Info size={15} />} disabled={!capabilities.inspectObject || Boolean(operation)}
                  onClick={() => void inspectObject(object.key)} />
                <Button type="text" size="small"
                  title={object.size > DOWNLOAD_LIMIT ? "超过 128 MiB 下载上限" : "下载对象"}
                  aria-label={`下载 ${object.key}`} icon={<Download size={15} />}
                  disabled={!capabilities.export || object.size > DOWNLOAD_LIMIT || Boolean(operation)}
                  onClick={() => void downloadObject(object.key)} />
              </div>
            ) },
          ]} />
      </div>
      <Modal open={Boolean(metadata)} title="对象元数据" footer={null} onCancel={() => setMetadata(null)}>
        {metadata && (
          <Descriptions size="small" column={1} className="wrap-anywhere select-text"
            items={[
              { key: "bucket", label: "Bucket", children: metadata.bucket },
              { key: "key", label: "对象键", children: metadata.key },
              { key: "size", label: "字节数", children: number.format(metadata.contentLength) },
              { key: "type", label: "Content-Type", children: metadata.contentType ?? "—" },
              { key: "etag", label: "ETag", children: metadata.etag ?? "—" },
              { key: "modified", label: "修改时间", children: metadata.lastModified ?? "—" },
            ]} />
        )}
      </Modal>
    </div>
  );
}
