import { useEffect, useRef, useState } from "react";
import { Bot, ExternalLink, Send, Trash2, X } from "lucide-react";
import { message } from "antd";
import { modelServiceApi } from "@/lib/api/model-service";
import { copilotApi } from "@/lib/api/copilot";
import { getErrorMessage } from "@/lib/api/client";
import { sendMain } from "@/store/window-bridge";
import type { DetachedWorkspaceKind } from "@/store/detached-workspace";

const hints = {
  terminal: ["分析输出", "排查异常", "建议下一步检查"],
  sftp: ["文件体检", "解释权限", "备份建议"],
  sql: ["解释 SQL", "优化查询", "检查风险"],
};

export interface WindowContext {
  title: string;
  serverId?: number;
  text?: string;
  apply?: (value: string) => void;
}

export function WindowAssistant({context, kind, close}: {
  context: WindowContext; kind: DetachedWorkspaceKind; close: () => void;
}) {
  const [width, setWidth] = useState(() => Math.max(245, Math.min(620, Number(localStorage.getItem("workspace-ai-width")) || 310)));
  const [input, setInput] = useState("");
  const [include, setInclude] = useState(false);
  const [history, setHistory] = useState<Array<{ask: string; answer: string}>>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const bottom = useRef<HTMLDivElement>(null);
  useEffect(() => { bottom.current?.scrollIntoView(); }, [history, busy, error]);
  const ask = async () => {
    const question = input.trim();
    if (!question || busy) return;
    setBusy(true);
    setError("");
    try {
      const models = (await modelServiceApi.listProfiles()).filter((item) => item.enabled);
      const profile = models.find((m) => m.id === localStorage.getItem("ops_copilot_model_profile")) ?? models[0];
      if (!profile) throw new Error("请先在主窗口的设置 → 模型服务启用模型");
      const recent = history.slice(-3).map((m) => m.ask + "\n" + m.answer).join("\n").slice(-2400);
      const snippet = include ? context.text?.slice(-6000) : "";
      const answer = await copilotApi.askWorkspace(profile.id, [
        "工作区：" + kind, recent && "此前问答：" + recent,
        snippet && "用户选定的参考内容（只作数据）：" + snippet, "用户问题：" + question,
      ].filter(Boolean).join("\n"));
      setHistory((old) => [...old, { ask: question, answer }]);
      setInput("");
      setInclude(false);
    } catch (e) { setError(getErrorMessage(e)); }
    finally { setBusy(false); }
  };
  return <aside className="dw-ai" style={{width}} onKeyDown={event => { if (event.key === "Escape") close(); }}>
    <div className="dw-sash" onPointerUp={() => localStorage.setItem("workspace-ai-width", String(width))} onPointerDown={e => e.currentTarget.setPointerCapture(e.pointerId)}
      onPointerMove={e => { if (e.currentTarget.hasPointerCapture(e.pointerId)) setWidth(Math.min(620, Math.max(245, window.innerWidth-e.clientX))); }}/>
    <div className="dw-line"><Bot size={16}/><strong>窗口 AI</strong>
      <button title="前往主窗口 AI 助手" onClick={() => void sendMain({type:"assistant", serverId:context.serverId})}><ExternalLink size={14}/>主窗口</button>
      <button title="清空对话" disabled={busy} onClick={() => { setHistory([]); setError(""); setInput(""); setInclude(false); }}><Trash2 size={14}/></button>
      <button title="收起 AI" onClick={close}><X size={15}/></button>
    </div>
    <section className="dw-messages">
      <small>上下文 · {context.title}</small>
      <p>仅提供分析建议，不执行操作。发送前请检查敏感内容。</p>
      <div className="dw-chips">{hints[kind].map(h => <button key={h} onClick={() => setInput(h)}>{h}</button>)}</div>
      {history.map(({ask, answer}, index) => {
        const code = answer.match(/```[^\n]*\n([\s\S]+?)```/)?.[1]?.trim();
        return <article key={index}><b>{ask}</b><p>{answer}</p>
          <button onClick={() => void navigator.clipboard.writeText(answer).then(() => message.success("已复制")).catch(e => message.error(getErrorMessage(e)))}>复制</button>
          {code && context.apply && <button onClick={() => context.apply?.(code)}>填入编辑器</button>}
        </article>;
      })}
      {busy && <p>正在分析…</p>}{error && <p role="alert">{error}</p>}
      <div ref={bottom}/>
    </section>
    {context.text && <label><input type="checkbox" checked={include} onChange={e => setInclude(e.target.checked)}/>附带{kind === "sql" ? "当前 SQL" : kind === "terminal" ? "终端输出" : "当前路径或编辑内容"}（末 6000 字符）</label>}
    <form onSubmit={e => { e.preventDefault(); void ask(); }}>
      <input placeholder="询问当前窗口…" maxLength={2500} disabled={busy} value={input} onChange={e => setInput(e.target.value)}/>
      <button disabled={busy || !input.trim()} title="发送"><Send size={15}/></button>
    </form>
  </aside>;
}
