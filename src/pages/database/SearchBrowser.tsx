import { useMemo, useState } from "react";
import { Alert, Button, Input, Select, Spin } from "antd";
import { Download, RefreshCw, Search } from "lucide-react";
import { save } from "@tauri-apps/plugin-dialog";
import { getErrorMessage } from "@/lib/api/client";
import { databaseApi, type DatabaseConnection, type SearchIndexItem, type SearchPage } from "@/lib/api/database";
import { fileApi } from "@/lib/api/file";
import { searchPageCsv } from "./search-export";

export default function SearchBrowser({ connection }: { connection: DatabaseConnection }) {
  const [health, setHealth] = useState<Record<string, unknown> | null>(null);
  const [indices, setIndices] = useState<SearchIndexItem[]>([]);
  const [index, setIndex] = useState("");
  const [query, setQuery] = useState('{"query":{"match_all":{}}}');
  const [pageSize, setPageSize] = useState(25);
  const [page, setPage] = useState<SearchPage | null>(null);
  const [mapping, setMapping] = useState<Record<string, unknown> | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [exporting, setExporting] = useState(false);
  const canRead = connection.capabilities.executeRead;

  const refreshCatalog = async () => {
    setBusy(true);
    setError("");
    try {
      const [nextHealth, nextIndices] = await Promise.all([
        databaseApi.searchClusterHealth(connection.id),
        databaseApi.searchIndices(connection.id),
      ]);
      setHealth(nextHealth);
      setIndices(nextIndices);
      if (index && !nextIndices.some((item) => item.index === index)) {
        setIndex("");
        setPage(null);
        setMapping(null);
      }
    } catch (cause) {
      setError(getErrorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  const loadPage = async (from: number) => {
    if (!index || !canRead || busy) return;
    setBusy(true);
    setError("");
    setMapping(null);
    try {
      setPage(await databaseApi.searchDocuments(connection.id, index, query, from, pageSize));
    } catch (cause) {
      setPage(null);
      setError(getErrorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  const loadMapping = async () => {
    if (!index || busy) return;
    setBusy(true);
    setError("");
    try {
      setMapping(await databaseApi.searchMapping(connection.id, index));
    } catch (cause) {
      setError(getErrorMessage(cause));
    } finally {
      setBusy(false);
    }
  };

  const exportPage = async (format: "json" | "csv") => {
    if (!page || exporting) return;
    setExporting(true);
    setError("");
    try {
      const path = await save({
        title: `导出 ${index} 当前页 ${format.toUpperCase()}`,
        defaultPath: `${index}-search-page.${format}`,
        filters: [{ name: format.toUpperCase(), extensions: [format] }],
      });
      if (!path) return;
      const content = format === "json"
        ? JSON.stringify(page.items, null, 2)
        : searchPageCsv(page.items);
      await fileApi.writeText(path, content);
    } catch (cause) {
      setError(getErrorMessage(cause));
    } finally {
      setExporting(false);
    }
  };

  const healthLabel = useMemo(() => {
    if (!health) return "尚未读取集群状态";
    return [
      health.cluster_name,
      health.status,
      typeof health.number_of_nodes === "number" ? `${health.number_of_nodes} 个节点` : null,
    ].filter((value) => value != null).join(" · ");
  }, [health]);

  if (!canRead) {
    return <Alert type="warning" showIcon message="当前连接未开放 Elasticsearch/OpenSearch 只读浏览" />;
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 overflow-auto p-2">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-xs text-[var(--text-secondary)]">只读</span>
        <Button size="small" icon={<RefreshCw size={14} />} loading={busy} onClick={() => void refreshCatalog()}>
          读取集群与索引
        </Button>
        <span role="status" className="min-w-0 flex-1 truncate text-xs" title={healthLabel}>{healthLabel}</span>
      </div>
      {error && <Alert type="error" showIcon message={error} />}
      {busy && <Spin size="small" />}
      <div className="flex flex-wrap items-center gap-2">
        <Select
          aria-label="搜索索引"
          className="min-w-56 flex-1"
          placeholder="先读取索引列表"
          value={index || undefined}
          options={indices.map((item) => ({
            value: item.index,
            label: `${item.index} · ${item.health ?? "未知"} · ${item.docsCount ?? "?"} 条`,
          }))}
          onChange={(value) => { setIndex(value); setPage(null); setMapping(null); }}
        />
        <Button size="small" disabled={!index || busy} onClick={() => void loadMapping()}>查看 Mapping</Button>
        <Select
          aria-label="Search 每页条数"
          size="small"
          value={pageSize}
          options={[10, 25, 50, 100].map((value) => ({ value, label: `${value} 条/页` }))}
          onChange={(value) => { setPageSize(value); setPage(null); }}
        />
      </div>
      <Input.TextArea
        aria-label="Search JSON 条件"
        value={query}
        onChange={(event) => setQuery(event.target.value)}
        autoSize={{ minRows: 3, maxRows: 6 }}
        spellCheck={false}
        className="font-mono text-xs"
      />
      <div className="flex flex-wrap items-center gap-2">
        <Button size="small" type="primary" icon={<Search size={14} />} disabled={!index || busy} onClick={() => void loadPage(0)}>
          搜索
        </Button>
        <Button size="small" disabled={!page || busy || page.from === 0} onClick={() => void loadPage(Math.max(0, (page?.from ?? 0) - pageSize))}>
          上一页
        </Button>
        <Button size="small" disabled={!page?.hasMore || busy} onClick={() => void loadPage((page?.from ?? 0) + pageSize)}>
          下一页
        </Button>
        <span role="status" className="mr-auto text-xs text-[var(--text-secondary)]">
          {page ? `第 ${page.from + 1}–${page.from + page.items.length} 条 · 共 ${page.total} 条 · 上限 10,000 条` : "搜索结果仅加载当前页"}
        </span>
        <Button size="small" icon={<Download size={14} />} disabled={!page || exporting} loading={exporting} onClick={() => void exportPage("json")}>导出 JSON</Button>
        <Button size="small" icon={<Download size={14} />} disabled={!page || exporting} loading={exporting} onClick={() => void exportPage("csv")}>导出 CSV</Button>
      </div>
      {mapping && (
        <pre aria-label="Elasticsearch/OpenSearch Mapping" tabIndex={0} className="max-h-72 overflow-auto rounded border border-[var(--border)] p-2 font-mono text-xs">
          {JSON.stringify(mapping, null, 2)}
        </pre>
      )}
      {page && (
        <pre aria-label="Elasticsearch/OpenSearch 搜索结果" tabIndex={0} className="min-h-48 flex-1 overflow-auto rounded border border-[var(--border)] p-2 font-mono text-xs">
          {JSON.stringify(page.items, null, 2)}
        </pre>
      )}
      {!health && !page && !mapping && !busy && !error && (
        <div role="status" className="flex-1 py-8 text-center text-xs text-[var(--text-secondary)]">读取集群状态和索引后开始搜索</div>
      )}
    </div>
  );
}
