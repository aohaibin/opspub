import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { save } from "@tauri-apps/plugin-dialog";
import { message, Spin } from "antd";
import { Download, Play } from "lucide-react";
import { getErrorMessage } from "@/lib/api/client";
import { databaseApi, type DatabaseConnection } from "@/lib/api/database";
import { resourceConnectionApi } from "@/lib/api/resource-connection";
import { fileApi } from "@/lib/api/file";
import { executeDatabaseSql } from "@/pages/database/database-sql-access";
import { sendMain, type SqlDraft } from "@/store/window-bridge";
import type { WindowContext } from "./WindowAssistant";

// 仅重排简单语句。带注释、字符串转义或特殊定界符的 SQL 保持原文，避免改写语义。
function formatSql(sql:string) {
  if (/--|\/\*|#|\$|\\|\[|\]/.test(sql)) {
    message.info("包含注释或方言定界符，请手动排版");
    return sql;
  }
  return sql.replace(/'(?:''|[^'])*'|"(?:""|[^"])*"|`(?:``|[^`])*`|\s+(?:from|where|group by|order by|having|limit|union|left join|right join|inner join|cross join|offset)\b/gi,
    part => /^\s/.test(part) ? "\n"+part.trim() : part);
}

const snippets = {
  mysql:["SELECT * FROM information_schema.processlist LIMIT 50;", "SELECT * FROM performance_schema.data_locks LIMIT 50;", "SELECT table_name, data_length FROM information_schema.tables ORDER BY data_length DESC LIMIT 10;"],
  postgres:["SELECT usename, state FROM pg_stat_activity LIMIT 50;", "SELECT * FROM pg_locks LIMIT 50;", "SELECT relname, pg_total_relation_size(relid) AS bytes FROM pg_stat_user_tables ORDER BY bytes DESC LIMIT 10;"],
};
export function DetachedSql({id,setContext}:{id:string; setContext:(v:WindowContext)=>void}) {
  const [draft,setDraft]=useState<SqlDraft>();
  const [connection,setConnection]=useState<DatabaseConnection>();
  const [names,setNames]=useState<string[]>([]);
  const [error,setError]=useState("");
  const [busy,setBusy]=useState(false);
  const [plan,setPlan]=useState(false);
  const [retry,setRetry]=useState(0);
  const running=useRef(false);
  useEffect(() => {
    let disposed=false;
    const timer=window.setTimeout(()=>setError("主窗口未返回查询标签，请停靠后重试。"),10000);
    const off=listen<SqlDraft>("workspace-sql",({payload})=>{
      if (disposed || payload.id!==id) return;
      window.clearTimeout(timer);
      setDraft(payload);
      setError("");
    });
    void off.then(()=> { if(!disposed) return sendMain({type:"sql-init",id,label:getCurrentWindow().label}); }).catch(e=>setError(getErrorMessage(e)));
    return ()=>{disposed=true;window.clearTimeout(timer);void off.then(fn=>fn());};
  },[id]);
  const connectionId=Number(draft?.connectionId);
  useEffect(()=>{
    if (!connectionId) return;
    let ignore=false;
    setError("");
    void databaseApi.list().then(async list=>{
      if(ignore)return;
      const conn=list.find(row=>row.id===connectionId);
      if(!conn || conn.capabilities?.executeRead===false) throw new Error("连接已删除或不支持 SQL 查询");
      setConnection(conn);
      const dbs=await databaseApi.listDatabases(connectionId);
      if(!ignore)setNames(dbs);
    }).catch(e=>{if(!ignore)setError(getErrorMessage(e));});
    return ()=>{ignore=true;};
  },[connectionId,retry]);
  const update=(patch:Partial<Pick<SqlDraft,"sql"|"db"|"result">>)=>{
    setDraft(old=>old && {...old,...patch});
    void sendMain({type:"sql-write",id,patch}).catch(e=>setError(getErrorMessage(e)));
  };
  useEffect(()=>{
    if(!draft)return;
    setContext({title:[connection?.name,draft.db,draft.title].filter(Boolean).join(" · "),text:draft.sql,
      apply:value=>{if(!running.current)update({sql:value});}});
  },[draft,connection,setContext]);
  if(!draft)return <div className="detached-native-empty">{error||<Spin/>}</div>;
  const {sql,db,result}=draft;
  const engine=connection?.engine.toLowerCase();
  const examples=engine==="mysql"||engine==="mariadb"?snippets.mysql:engine==="postgresql"||engine==="postgres"?snippets.postgres:null;
  const run=async(explain=false)=>{
    if(running.current || !connection || !db || !sql.trim())return;
    running.current=true;setBusy(true);setError("");setPlan(explain);
    update({result:null});
    try {
      const statement=explain&&!/^\s*explain\b/i.test(sql)?(engine==="sqlite"?"EXPLAIN QUERY PLAN ":"EXPLAIN ")+sql:sql;
      const capabilities=await resourceConnectionApi.capabilities({kind:"saved",id:connectionId});
      if(!capabilities.executeRead)throw new Error("该连接不支持 SQL 查询");
      const execution=await executeDatabaseSql(capabilities,statement,()=>databaseApi.query(connectionId,statement,db),setError);
      if(execution.executed) update({result:execution.value});
    } catch(e) {setError(getErrorMessage(e));}
    finally {running.current=false;setBusy(false);}
  };
  const exportCsv=async()=>{
    if(!result)return;
    try{
      const path=await save({title:"导出 CSV",defaultPath:"query-result.csv",filters:[{name:"CSV",extensions:["csv"]}]});
      if(!path)return;
      const csv=[result.columns,...result.rows].map(row=>row.map(v=>'"'+String(v??"").replace(/"/g,'""')+'"').join(",")).join("\r\n");
      await fileApi.writeText(path,"\uFEFF"+csv);
      message.success("查询结果已导出");
    } catch(e){setError(getErrorMessage(e));}
  };
  return <div className="dw-column" data-workspace-busy={busy||undefined}>
    <div className="dw-line dw-tools">
      <select aria-label="选择数据库" disabled={busy} value={db} onChange={e=>{update({db:e.target.value,result:null});setError("");}}>
        {!db&&<option value="">选择数据库</option>}
        {[...new Set([...names,...(db?[db]:[])])].map(name=><option key={name} value={name}>库: {name}</option>)}
      </select>
      <button className="dw-primary" disabled={busy||!connection||!sql.trim()||!db} onClick={()=>void run()}><Play size={13}/>执行</button>
      <button disabled={busy||!connection||!sql.trim()||!db} onClick={()=>void run(true)}>EXPLAIN</button>
      <button disabled={busy} onClick={()=>update({sql:formatSql(sql)})}>格式</button>
      <select aria-label="SQL 模板" disabled={busy} value="" onChange={e=>update({sql:sql+(sql?"\n":"")+e.target.value})}>
        <option disabled value="">模板…</option><option value="SELECT 1;">连接检查</option>
        {examples?.map((value,i)=><option key={i} value={value}>{["在线用户","锁排查","大表 Top10"][i]}</option>)}
      </select>
      <button disabled={busy} onClick={()=>{update({sql:"",result:null});setError("");}}>清空</button>
    </div>
    <textarea className="dw-sql" spellCheck={false} aria-label="独立 SQL 编辑器" value={sql} readOnly={busy}
      onKeyDown={e=>{if((e.ctrlKey||e.metaKey)&&e.key==="Enter"){e.preventDefault();void run();}}}
      onChange={e=>update({sql:e.target.value})}/>
    <div className="dw-line dw-tools"><strong>{plan?"执行计划":"查询结果"}</strong>
      {result&&<span>{result.columns.length?result.rows.length:result.affectedRows} 行 · {result.timeMs} ms</span>}
      {result?.columns.length ? <button onClick={()=>void exportCsv()}><Download size={13}/>导出 CSV</button>:null}
    </div>
    <section className="dw-result">
      {error&&<p role="alert">{error} <button onClick={()=>setRetry(r=>r+1)}>重新加载连接</button></p>}
      {busy?<Spin/>:result?<table><thead><tr>{result.columns.map((c,i)=><th key={i}>{c}</th>)}</tr></thead>
        <tbody>{result.rows.map((row,i)=><tr key={i}>{row.map((v,j)=><td key={j}>{v}</td>)}</tr>)}</tbody></table>:!error&&<p>等待执行查询</p>}
    </section>
    <footer className="dw-status">Ctrl + Enter 执行 · 停靠时保留查询和结果<span>{connection?.engine}</span></footer>
  </div>;
}
