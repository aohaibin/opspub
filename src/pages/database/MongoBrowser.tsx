import { useEffect, useLayoutEffect, useMemo, useState } from "react";
import { Alert, Button, Select, Spin } from "antd";
import { ChevronLeft, ChevronRight, Download, RefreshCw } from "lucide-react";
import { getErrorMessage } from "@/lib/api/client";
import type { DatabaseConnection } from "@/lib/api/database";
import { mongoBrowserApi, type MongoPage } from "@/lib/api/mongo-browser";

function usePage<T>(load: (cursor: number | null) => Promise<MongoPage<T>>) {
  const [history, setHistory] = useState<(number | null)[]>([null]);
  const [revision, setRevision] = useState(0);
  const cursor = history[history.length - 1];
  const [result, setResult] = useState<{ cursor: number | null; revision: number; load: typeof load; page?: MongoPage<T>; error?: string }>();
  useEffect(() => {
    let current = true;
    void load(cursor).then(
      (page) => {
        if (current) setResult({ cursor, revision, load, page });
        else releaseExport(page.exportToken);
      },
      (error: unknown) => { if (current) setResult({ cursor, revision, load, error: getErrorMessage(error) }); },
    );
    return () => { current = false; };
  }, [cursor, revision, load]);
  const visible = result?.cursor === cursor && result.revision === revision && result.load === load ? result : undefined;
  const nextCursor = visible?.page?.nextCursor;
  return {
    page: visible?.page,
    error: visible?.error,
    loading: !visible,
    pageNumber: history.length,
    previous: history.length > 1 ? () => setHistory(history.slice(0, -1)) : undefined,
    next: nextCursor != null ? () => setHistory([...history, nextCursor]) : undefined,
    refresh: () => setRevision((value) => value + 1),
  };
}

function releaseExport(token: string | null | undefined) {
  if (token) void mongoBrowserApi.revokeExport(token).catch(() => undefined);
}

function PageActions({ state }: { state: ReturnType<typeof usePage<unknown>> }) {
  return (
    <div className="flex flex-wrap items-center gap-1 text-xs">
      <Button size="small" title="上一页" aria-label="上一页" icon={<ChevronLeft size={14} />} disabled={state.loading || !state.previous} onClick={state.previous} />
      <span className="tabular-nums">第 {state.pageNumber} 页</span>
      <Button size="small" title="下一页" aria-label="下一页" icon={<ChevronRight size={14} />} disabled={!state.next} onClick={state.next} />
      <Button size="small" title="刷新当前页" aria-label="刷新当前页" icon={<RefreshCw size={14} />} loading={state.loading} onClick={state.refresh} />
    </div>
  );
}

function Catalog({ label, load, selected, onSelect }: {
  label: string;
  load: (cursor: number | null) => Promise<MongoPage<string>>;
  selected: string;
  onSelect: (name: string) => void;
}) {
  const state = usePage(load);
  return (
    <section aria-label={label} className="min-w-0 space-y-1.5">
      <h3 className="text-xs text-[var(--text-secondary)]">{label}</h3>
      <PageActions state={state} />
      {state.error && <Alert type="error" showIcon message={state.error} />}
      {state.page?.limitReached && <div role="status" className="text-xs">已达到 500 项浏览上限</div>}
      {state.page?.items.length === 0 && <div role="status" className="text-xs text-[var(--text-secondary)]">本页无可显示的{label}</div>}
      {state.page?.items.map((name) => (
        <button key={name} type="button" title={name} aria-pressed={selected === name} onClick={() => onSelect(name)}
          className="block w-full truncate rounded px-2 py-1 text-left font-mono text-xs hover:bg-[var(--bg-hover)] aria-pressed:bg-[var(--nav-active-bg)]">
          {name}
        </button>
      ))}
    </section>
  );
}

function Documents({ id, database, collection, limit, canExport }: {
  id: number; database: string; collection: string; limit: number; canExport: boolean;
}) {
  const load = useMemo(() => (cursor: number | null) => (
    mongoBrowserApi.documents(id, database, collection, cursor, limit)
  ), [id, database, collection, limit]);
  const state = usePage(load);
  const json = useMemo(() => state.page ? JSON.stringify(state.page.items) : null, [state.page]);
  const preview = useMemo(() => {
    if (!state.page || json === null) return null;
    if (json.length < 32_768) return JSON.stringify(state.page.items, null, 2);
    return `[\n  ${state.page.items.map((item) => JSON.stringify(item)).join(",\n  ")}\n]`;
  }, [json, state.page]);
  const [exportStatus, setExportStatus] = useState<{ type: "error" | "success"; message: string }>();
  const [exporting, setExporting] = useState(false);
  const selection = useMemo(() => ({ current: true }), [state.page, canExport]);
  useLayoutEffect(() => {
    selection.current = true;
    setExporting(false);
    setExportStatus(undefined);
    return () => { selection.current = false; };
  }, [selection]);
  const exportToken = canExport ? state.page?.exportToken : undefined;
  useLayoutEffect(() => () => releaseExport(exportToken), [exportToken]);

  const exportPage = async () => {
    const token = state.page?.exportToken;
    if (!canExport || !token || exporting) return;
    setExporting(true);
    setExportStatus(undefined);
    try {
      const count = await mongoBrowserApi.exportPage(id, token);
      if (count !== null && selection.current) setExportStatus({ type: "success", message: `已导出当前页 ${count} 条文档` });
    } catch (error) {
      if (selection.current) setExportStatus({ type: "error", message: getErrorMessage(error) });
    } finally {
      if (selection.current) setExporting(false);
    }
  };

  return (
    <div className="flex min-h-0 min-w-0 flex-col gap-2">
      <div className="flex shrink-0 flex-wrap items-center gap-2">
        <PageActions state={state} />
        <Button size="small" icon={<Download size={14} />} disabled={!canExport || !state.page?.exportToken} loading={exporting} onClick={() => void exportPage()}>导出当前页 JSON</Button>
        {state.page && <span className="text-xs tabular-nums">{state.page.items.length} 条</span>}
      </div>
      {exportStatus && <Alert type={exportStatus.type} showIcon message={exportStatus.message} />}
      {state.error && <Alert type="error" showIcon message={state.error} />}
      {state.page?.truncated && <Alert type="warning" showIcon message="本页达到字节上限，部分字段或条目已裁切。" />}
      {state.page?.limitReached && <div role="status" className="text-xs">已达到 5000 条文档浏览上限</div>}
      {state.loading && <div role="status" className="p-2"><Spin size="small" /></div>}
      {preview !== null && (
        <pre aria-label="文档 Extended JSON" tabIndex={0} className="min-h-0 flex-1 select-text overflow-auto rounded border border-[var(--border)] p-2 font-mono text-xs">{preview}</pre>
      )}
    </div>
  );
}

export default function MongoBrowser({ connection }: { connection: DatabaseConnection }) {
  const [database, setDatabase] = useState(connection.namespace || connection.databaseName || "");
  const [collection, setCollection] = useState("");
  const [limit, setLimit] = useState(25);
  const { id, capabilities } = connection;
  const loadDatabases = useMemo(() => (cursor: number | null) => mongoBrowserApi.databases(id, cursor), [id]);
  const loadCollections = useMemo(() => (cursor: number | null) => mongoBrowserApi.collections(id, database, cursor), [id, database]);
  if (capabilities?.executeRead === false) {
    return <Alert type="warning" showIcon message="当前连接未开放 MongoDB 只读浏览" />;
  }
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2 p-2">
      <div className="flex shrink-0 flex-wrap items-center gap-2 text-xs">
        <span className="min-w-0 flex-1 truncate font-mono" title={[database, collection].filter(Boolean).join(" / ")}>{[database, collection].filter(Boolean).join(" / ") || "请选择数据库"}</span>
        <span>每页文档数</span>
        <Select aria-label="每页文档数" size="small" value={limit} options={[10, 25, 50].map((value) => ({ value, label: value }))} onChange={setLimit} />
      </div>
      <div className="grid min-h-0 flex-1 grid-rows-[minmax(0,1fr)_minmax(0,2fr)] gap-2 xl:grid-cols-[minmax(10rem,30%)_minmax(0,1fr)] xl:grid-rows-1">
        <div className="min-w-0 space-y-3 overflow-auto rounded border border-[var(--border)] p-2">
          {capabilities?.listNamespaces && (
            <Catalog label="数据库" load={loadDatabases} selected={database} onSelect={(name) => {
              if (name !== database) { setDatabase(name); setCollection(""); }
            }} />
          )}
          {database && capabilities?.listObjects !== false && (
            <Catalog key={database} label="集合" load={loadCollections} selected={collection} onSelect={setCollection} />
          )}
          {capabilities?.listObjects === false && <div role="status" className="text-xs text-[var(--text-secondary)]">当前连接未开放集合列表</div>}
        </div>
        {database && collection && capabilities?.listObjects !== false ? (
          <Documents key={JSON.stringify([database, collection, limit])} id={id} database={database} collection={collection} limit={limit} canExport={capabilities?.export === true} />
        ) : <p className="p-2 text-xs text-[var(--text-secondary)]">请选择集合</p>}
      </div>
    </div>
  );
}
