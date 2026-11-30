import { useMemo, useState } from "react";
import { Button, Empty, Input, Modal, Pagination, Popconfirm, Segmented, Switch, Tag, message } from "antd";
import { Box, Copy, Database, Eye, FolderCog, FolderPlus, Globe, Network, Pencil, Plus, Rocket, Search, ShieldCheck, Trash2, Workflow } from "lucide-react";
import { getErrorMessage } from "@/lib/api/client";
import { skillsApi } from "@/lib/api/skills";
import { DEFAULT_SKILL_CATEGORIES, inferSkillCategory, parseBuiltinSkills, parseUserSkills, SKILLS_STORAGE_KEY, type ChatSkill } from "@/lib/copilot-skills";
import { DEFAULT_SKILL_BODY, SkillDrawer, skillHeader, type SkillPanel } from "./SkillDrawer";
import skillsIndex from "../../../docs/skills-index-20261006.md?raw";

const BUILTIN_SKILLS = parseBuiltinSkills(skillsIndex);
const CATEGORY_STORAGE_KEY = "opspub_skill_categories";
type SkillSource = ChatSkill["source"];
type View = "skills" | "experiences" | "runbooks";
type SourceFilter = "all" | SkillSource;
type Experience = { id: string; title: string; category: string; summary: string; steps: string[]; date: string };

const CATEGORY_ICONS: Record<string, typeof ShieldCheck> = {
  "系统与安全": ShieldCheck,
  "网站与证书": Globe,
  "数据库与缓存": Database,
  "容器与中间件": Box,
  "网络与传输": Network,
  "部署与监控": Rocket,
  "我的自定义": FolderCog,
};
const PROMPT_SAMPLES = ["nginx 502 怎么排查", "docker 容器一直 restarting"];
const EXPERIENCES: Experience[] = [
  { id: "exp-nginx-502", title: "Nginx 502 Bad Gateway 突发排障 SOP", category: "网站与证书", summary: "从 upstream、PHP-FPM/Node 进程池和错误日志入手，逐步缩小连接超时原因。", steps: ["确认 Nginx 配置语法和 upstream 状态", "检查后端进程池与连接数", "核对 error.log 时间窗口", "确认影响范围后平滑重载"], date: "2026-08-19" },
  { id: "exp-pg-lock", title: "PostgreSQL 长事务与行锁诊断", category: "数据库与缓存", summary: "定位长事务、阻塞关系和连接池耗尽原因，输出只读诊断结果。", steps: ["查询活跃事务和等待事件", "确认阻塞链与事务持续时间", "核对应用连接池状态", "生成诊断建议并交由负责人确认"], date: "2026-07-22" },
  { id: "exp-docker-oom", title: "Docker 容器 OOMKilled 恢复预案", category: "容器与中间件", summary: "从内核日志、容器限制和应用内存曲线判断是否为 cgroup 限制。", steps: ["读取 dmesg OOM 记录", "查看容器资源限制", "确认应用是否存在内存泄漏", "提交资源调整审批"], date: "2026-06-11" },
  { id: "exp-inode", title: "Linux Inode 耗尽排查", category: "系统与安全", summary: "定位大量小文件目录，先统计再给出可回滚的清理方案。", steps: ["检查 df -i", "按目录统计文件数量", "确认缓存和临时文件归属", "生成人工执行清单"], date: "2026-05-03" },
];

function loadUserSkills(): ChatSkill[] {
  try { return parseUserSkills(localStorage.getItem(SKILLS_STORAGE_KEY)); } catch { return []; }
}

function loadCategories(): string[] {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(CATEGORY_STORAGE_KEY) ?? "[]");
    const custom = Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === "string" && item.trim().length > 0) : [];
    return [...new Set([...DEFAULT_SKILL_CATEGORIES, ...custom])];
  } catch { return [...DEFAULT_SKILL_CATEGORIES]; }
}

function IconForCategory({ category, size = 17 }: { category: string; size?: number }) {
  const Icon = CATEGORY_ICONS[category] ?? FolderCog;
  return <Icon size={size} aria-hidden="true" />;
}

function ExperienceList({ onTest }: { onTest: (prompt: string) => void }) {
  return <div className="custom-scrollbar min-h-0 flex-1 overflow-y-auto">
    <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border)] pb-3 text-xs text-[var(--text-secondary)]"><span>故障复盘与处置 SOP</span><Button type="link" size="small" onClick={() => message.info("经验同步需要接入团队知识库服务")}>同步最新复盘</Button></div>
    <div className="mt-3 grid gap-3 lg:grid-cols-2">{EXPERIENCES.map((item) => <article key={item.id} className="min-w-0 rounded-lg border border-[var(--border)] bg-[var(--bg-secondary)] p-4"><div className="flex flex-wrap items-center justify-between gap-2"><Tag color="gold">{item.category}</Tag><time className="text-xs text-[var(--text-secondary)]" dateTime={item.date}>{item.date}</time></div><h2 className="mt-3 text-sm font-bold">{item.title}</h2><p className="mt-2 text-xs leading-relaxed text-[var(--text-secondary)]">{item.summary}</p><ol className="mt-3 list-decimal space-y-1 pl-4 text-xs leading-relaxed text-[var(--text-secondary)]">{item.steps.map((step) => <li key={step}>{step}</li>)}</ol><div className="mt-3 flex justify-end"><Button size="small" onClick={() => onTest(`${item.title}，${item.summary}`)}>测试匹配技能</Button></div></article>)}</div>
  </div>;
}

export default function SkillsPage() {
  const [view, setView] = useState<View>("skills");
  const [source, setSource] = useState<SourceFilter>("all");
  const [showBuiltin, setShowBuiltin] = useState(true);
  const [query, setQuery] = useState("");
  const [promptInput, setPromptInput] = useState("");
  const [prompt, setPrompt] = useState("");
  const [userSkills, setUserSkills] = useState(loadUserSkills);
  const [categories, setCategories] = useState(loadCategories);
  const [categoryFilter, setCategoryFilter] = useState("全部分类");
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const [panel, setPanel] = useState<SkillPanel | null>(null);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(12);
  const [categoryModalOpen, setCategoryModalOpen] = useState(false);
  const [newCategory, setNewCategory] = useState("");
  const [categoryTarget, setCategoryTarget] = useState<string | undefined>();
  const allSkills = useMemo(() => [...userSkills, ...BUILTIN_SKILLS], [userSkills]);
  const visibleSkills = useMemo(() => {
    const search = query.trim().toLowerCase();
    const matchText = prompt.toLowerCase();
    return allSkills.filter((skill) => { const category = skill.category ?? inferSkillCategory(skill.name, skill.description, skill.triggers, skill.source); const searchable = `${skill.name} ${skill.description} ${skill.triggers.join(" ")} ${category}`.toLowerCase(); return (source === "all" || skill.source === source) && (showBuiltin || skill.source !== "builtin") && (categoryFilter === "全部分类" || category === categoryFilter) && searchable.includes(search); }).map((skill) => ({ ...skill, category: skill.category ?? inferSkillCategory(skill.name, skill.description, skill.triggers, skill.source), matches: [...new Set(skill.triggers)].filter((trigger) => matchText.includes(trigger.toLowerCase())) })).sort((a, b) => b.matches.length - a.matches.length || a.name.localeCompare(b.name));
  }, [allSkills, categoryFilter, prompt, query, showBuiltin, source]);
  const pageCount = Math.max(1, Math.ceil(visibleSkills.length / pageSize));
  const currentPage = Math.min(page, pageCount);
  const pageSkills = visibleSkills.slice((currentPage - 1) * pageSize, currentPage * pageSize);
  const groups = useMemo(() => categories.map((category) => ({ category, skills: pageSkills.filter((skill) => skill.category === category) })).filter((group) => group.skills.length > 0), [categories, pageSkills]);
  const matchedCount = visibleSkills.filter((skill) => skill.matches.length > 0).length;
  function changePage(next: number) { setPage(next); }
  function runMatch(value: string) { setPromptInput(value); setPrompt(value.trim()); setView("skills"); changePage(1); }
  function openCreate(category?: string) { setPanel({ mode: "create", skill: { id: crypto.randomUUID(), source: "user", category: category ?? "我的自定义", name: "", description: "", triggers: [], dangerous: [], content: DEFAULT_SKILL_BODY, hits: 0 } }); }
  function updateUserSkills(next: ChatSkill[]) { setUserSkills(next); try { localStorage.setItem(SKILLS_STORAGE_KEY, JSON.stringify(next)); } catch { message.warning("技能已更新，但本地缓存写入失败"); } }
  function openNewCategory(target?: string) { setCategoryTarget(target); setNewCategory(""); setCategoryModalOpen(true); }
  function saveNewCategory() { const value = newCategory.trim(); if (!value) { message.warning("请输入分类名称"); return; } if (categories.includes(value)) { message.warning("分类已存在"); return; } const next = [...categories, value]; setCategories(next); setCategoryFilter(value); setCategoryModalOpen(false); try { localStorage.setItem(CATEGORY_STORAGE_KEY, JSON.stringify(next.filter((item) => !DEFAULT_SKILL_CATEGORIES.includes(item as typeof DEFAULT_SKILL_CATEGORIES[number])))); } catch { message.warning("分类已创建，但本地缓存写入失败"); } if (categoryTarget) openCreate(value); message.success("分类已创建"); }
  async function saveSkill(skill: ChatSkill) {
    if (saving || !panel || panel.mode === "detail") return;
    if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(skill.name)) { message.warning("技能名称须为小写字母、数字、连字符或下划线"); return; }
    if (!skill.description || !skill.triggers.length) { message.warning("请填写技能描述和至少一个触发词"); return; }
    if (allSkills.some((item) => item.id !== skill.id && item.name.toLowerCase() === skill.name.toLowerCase())) { message.warning("技能名称已存在"); return; }
    setSaving(true);
    try { await skillsApi.save(skill.name, `${skillHeader(skill)}\n\n${skill.content}\n`); if (panel.mode === "edit" && panel.skill.name !== skill.name) await skillsApi.remove(panel.skill.name); const normalized = { ...skill, category: skill.category ?? "我的自定义" }; updateUserSkills(panel.mode === "create" ? [normalized, ...userSkills] : userSkills.map((item) => item.id === skill.id ? normalized : item)); setSource(panel.mode === "create" ? "user" : source); setQuery(""); setPanel(null); message.success("技能已保存"); } catch (error) { message.error(getErrorMessage(error)); } finally { setSaving(false); }
  }
  async function deleteSkill(skill: ChatSkill) { if (deleting || skill.source !== "user") return; setDeleting(true); try { await skillsApi.remove(skill.name); updateUserSkills(userSkills.filter((item) => item.id !== skill.id)); message.success("技能已删除"); } catch (error) { message.error(getErrorMessage(error)); } finally { setDeleting(false); } }
  function duplicateSkill(skill: ChatSkill) { const base = `${skill.name}-custom`; let name = base; let index = 2; while (allSkills.some((item) => item.name === name)) { name = `${base}-${index}`; index += 1; } setPanel({ mode: "create", skill: { ...skill, id: crypto.randomUUID(), source: "user", name, category: skill.category ?? "我的自定义", hits: 0 } }); }

  return <div className="ops-skills-workspace flex h-full min-h-0 min-w-0 flex-col gap-3 text-[var(--text-primary)]">
    <header className="shrink-0 border-b border-[var(--border)] pb-2.5"><Segmented<View> aria-label="技能库视图" value={view} onChange={setView} options={[{ value: "skills", label: `技能 ${allSkills.length}` }, { value: "experiences", label: `经验库 ${EXPERIENCES.length}` }, { value: "runbooks", label: "Runbook 0" }]} /></header>
    {view === "skills" && <>
      <section className="shrink-0 rounded-lg border border-[var(--border)] bg-[var(--bg-secondary)] p-3"><div className="flex flex-wrap items-center gap-2"><div className="flex items-center gap-2 text-sm font-semibold"><Workflow size={16} className="text-[var(--accent)]" />AI 智能生成技能</div><span className="text-xs text-[var(--text-secondary)]">输入需求后匹配现有技能，或生成新的技能草稿</span></div><form className="mt-3 flex flex-wrap items-center gap-2" onSubmit={(event) => { event.preventDefault(); runMatch(promptInput); }}><Input className="min-w-60 flex-1" value={promptInput} placeholder="例如：检查生产服务器上的 Docker 容器" onChange={(event) => setPromptInput(event.target.value)} /><Button htmlType="submit" type="primary" disabled={!promptInput.trim()}>生成技能建议</Button><Button htmlType="button" onClick={() => openCreate()}>新建技能</Button></form><div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-[var(--text-secondary)]">{PROMPT_SAMPLES.map((sample) => <Button key={sample} size="small" type="link" className="h-auto p-0" onClick={() => runMatch(sample)}>{sample}</Button>)}{prompt && <span role="status">当前命中 {matchedCount} 项</span>}</div></section>
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-2.5"><div className="flex min-w-0 flex-wrap items-center gap-2.5"><Segmented<SourceFilter> aria-label="技能来源" value={source} onChange={(value) => { setSource(value); setPage(1); }} options={[{ value: "all", label: `全部 ${allSkills.length}` }, { value: "user", label: `我的 ${userSkills.length}` }, { value: "builtin", label: `内置 ${BUILTIN_SKILLS.length}` }]} /><Input aria-label="搜索技能" allowClear value={query} onChange={(event) => { setQuery(event.target.value); setPage(1); }} prefix={<Search size={14} />} placeholder="搜索名称、描述、触发词或分类" className="w-64 max-w-full" /><label className="inline-flex items-center gap-2 whitespace-nowrap text-xs text-[var(--text-secondary)]"><Switch size="small" checked={showBuiltin} onChange={(checked) => { setShowBuiltin(checked); if (!checked && source === "builtin") setSource("all"); setPage(1); }} />显示内置</label></div><div className="flex items-center gap-2"><Button icon={<FolderPlus size={15} />} onClick={() => openNewCategory()}>新建分类</Button><Button type="primary" icon={<Plus size={15} />} onClick={() => openCreate(categoryFilter === "全部分类" ? undefined : categoryFilter)} disabled={deleting}>新建技能</Button></div></div>
      <div className="custom-scrollbar flex shrink-0 gap-2 overflow-x-auto pb-1" aria-label="技能分类筛选"><Button size="small" type={categoryFilter === "全部分类" ? "primary" : "default"} onClick={() => { setCategoryFilter("全部分类"); setPage(1); }}>全部分类</Button>{categories.map((category) => <Button size="small" key={category} type={categoryFilter === category ? "primary" : "default"} icon={<IconForCategory category={category} size={14} />} onClick={() => { setCategoryFilter(category); setPage(1); }}>{category}</Button>)}</div>
      <section aria-label="技能列表" className="custom-scrollbar min-h-0 flex-1 overflow-y-auto pr-1">{groups.length ? groups.map(({ category, skills }) => { const isCollapsed = collapsed[category] ?? false; return <section key={category} className="mb-4 rounded-lg border border-[var(--border)] bg-[var(--bg-secondary)]"><header className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--border)] px-4 py-3"><button type="button" className="flex min-w-0 items-center gap-2 text-left" onClick={() => setCollapsed((current) => ({ ...current, [category]: !isCollapsed }))}><IconForCategory category={category} /><span className="font-semibold">{category}</span><Tag className="m-0" color="blue">{skills.length}</Tag><span className="text-xs text-[var(--text-secondary)]">{isCollapsed ? "展开" : "折叠"}</span></button><Button size="small" icon={<Plus size={14} />} onClick={() => openCreate(category)}>新建到此类</Button></header>{!isCollapsed && <div className="grid gap-3 p-3 sm:grid-cols-2 xl:grid-cols-3 2xl:grid-cols-4">{skills.map((skill) => <article key={skill.id} className="group min-w-0 rounded-lg border border-[var(--border)] bg-[var(--bg-primary)] p-3 transition-colors hover:border-[var(--accent)]"><div className="flex items-start justify-between gap-2"><button type="button" className="flex min-w-0 items-center gap-2 text-left" onClick={() => setPanel({ mode: "detail", skill })}><span className="grid size-8 shrink-0 place-items-center rounded-md bg-[var(--bg-tertiary)] text-[var(--accent)]"><IconForCategory category={category} size={16} /></span><span className="min-w-0"><span className="block truncate font-mono text-sm font-semibold group-hover:text-[var(--accent)]">{skill.name}</span><span className="mt-1 block"><Tag className="m-0" color={skill.source === "user" ? "green" : "default"}>{skill.source === "user" ? "我的" : "内置"}</Tag></span></span></button><div className="flex shrink-0 items-center gap-0.5">{skill.source === "builtin" && <Button size="small" type="text" icon={<Copy size={14} />} title="复制为自定义技能" aria-label="复制为自定义技能" onClick={() => duplicateSkill(skill)} />}{skill.source === "user" && <><Button size="small" type="text" icon={<Pencil size={14} />} title="编辑技能" aria-label="编辑技能" onClick={() => setPanel({ mode: "edit", skill })} /><Popconfirm title="删除技能？" description={skill.name} okText="删除" cancelText="取消" okButtonProps={{ danger: true }} disabled={deleting} onConfirm={() => deleteSkill(skill)}><Button size="small" danger type="text" icon={<Trash2 size={14} />} title="删除技能" aria-label="删除技能" /></Popconfirm></>}</div></div><button type="button" className="mt-3 block w-full text-left" onClick={() => setPanel({ mode: "detail", skill })}><p className="m-0 min-h-10 text-xs leading-relaxed text-[var(--text-secondary)]">{skill.description || "暂无描述"}</p><div className="mt-3 flex flex-wrap gap-1">{skill.triggers.slice(0, 4).map((trigger) => <Tag key={trigger} className="m-0 max-w-full whitespace-normal" color={skill.matches.includes(trigger) ? "cyan" : "default"}>{trigger}</Tag>)}{skill.triggers.length > 4 && <Tag className="m-0">+{skill.triggers.length - 4}</Tag>}</div></button><footer className="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 border-t border-[var(--border)] pt-2 text-[11px] text-[var(--text-secondary)]"><span>{skill.dangerous.length ? <span className="text-[var(--danger)]">危险 {skill.dangerous.length}</span> : "只读"}</span><span>触发词 {skill.triggers.length}</span><span>命中 {skill.hits ?? skill.matches.length}</span><Button size="small" type="link" className="ml-auto h-auto p-0" onClick={() => setPanel({ mode: "detail", skill })}><Eye size={13} className="mr-1 inline" />查看</Button></footer></article>)}</div>}</section>; }) : <div className="grid min-h-48 place-items-center rounded-lg border border-dashed border-[var(--border)]"><Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description="没有匹配的技能"><Button type="primary" onClick={() => openCreate(categoryFilter === "全部分类" ? undefined : categoryFilter)}>新建技能</Button></Empty></div>}</section>
      <footer className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-t border-[var(--border)] pt-2 text-xs text-[var(--text-secondary)]"><span>共 {visibleSkills.length} 项技能</span><Pagination size="small" current={currentPage} pageSize={pageSize} total={visibleSkills.length} pageSizeOptions={[12, 24, 48]} showSizeChanger onChange={(next, size) => { setPage(size === pageSize ? next : 1); setPageSize(size); }} /></footer>
    </>}
    {view === "experiences" && <ExperienceList onTest={(value) => { setSource("all"); setQuery(""); setShowBuiltin(true); runMatch(value); }} />}
    {view === "runbooks" && <div className="grid min-h-0 flex-1 place-items-center overflow-auto"><Empty image={<Workflow size={36} className="mx-auto mt-4 text-[var(--text-muted)]" />} description="暂无 Runbook"><Button onClick={() => setView("experiences")}>查看处置经验</Button></Empty></div>}
    <SkillDrawer panel={panel} saving={saving} categories={categories} onCreateCategory={() => openNewCategory()} onClose={() => { if (!saving) setPanel(null); }} onEdit={(skill) => setPanel({ mode: "edit", skill })} onSave={saveSkill} />
    <Modal title="新建技能分类" open={categoryModalOpen} okText="创建" cancelText="取消" onOk={saveNewCategory} onCancel={() => setCategoryModalOpen(false)}><Input autoFocus value={newCategory} placeholder="例如：云原生平台" maxLength={32} onChange={(event) => setNewCategory(event.target.value)} onPressEnter={saveNewCategory} /></Modal>
  </div>;
}
