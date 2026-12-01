import { useState } from "react";
import { Alert, Button, Input, Modal, Segmented, Select, Space, Tag } from "antd";
import { BookOpen, Copy, Pencil, Rocket, Save } from "lucide-react";
import ReactMarkdown from "react-markdown";
import { getErrorMessage } from "@/lib/api/client";
import { parseRecipeSource, recipeSource, RECIPE_OPTIONS, RECIPE_STAGES, validateRecipe, type RecipePreset } from "./recipes";

type Tab = "view" | "edit" | "source";
type Props = {
  initial: RecipePreset;
  builtin?: RecipePreset;
  creating: boolean;
  busy: boolean;
  applyDisabled: boolean;
  onSave: (recipe: RecipePreset) => Promise<void>;
  onReset: () => void;
  onDelete: () => void;
  onClone: (recipe: RecipePreset) => void;
  onApply: (recipe: RecipePreset) => void;
  onClose: () => void;
};

function RecipeForm({ draft, locked, onChange }: {
  draft: RecipePreset;
  locked: boolean;
  onChange: (value: RecipePreset) => void;
}) {
  function field(key: "key" | "description" | "targetName" | "remotePath" | "artifactPath" | "healthCommand", label: string) {
    return <label>{label}<Input value={draft[key]} disabled={key === "key" && locked}
      onChange={(event) => onChange({ ...draft, [key]: event.target.value })} /></label>;
  }

  return <div className="deployment-recipe-form">
    <div className="deployment-form-grid">
      {field("key", "配方标识（小写字母、数字或连字符）")}
      <div>
        <label htmlFor="deploy-recipe-engine">部署方式</label>
        <Select id="deploy-recipe-engine" className="w-full" value={draft.engine} options={RECIPE_OPTIONS}
          onChange={(engine: RecipePreset["engine"]) => onChange({ ...draft, engine, requires: RECIPE_STAGES[engine].requires })} />
      </div>
    </div>
    {field("description", "配方描述")}
    <div className="deployment-form-grid">
      <div><label htmlFor="deploy-recipe-tags">适用标签</label>
        <Select id="deploy-recipe-tags" className="w-full" mode="tags" value={draft.tags} tokenSeparators={[",", "，"]}
          onChange={(tags: string[]) => onChange({ ...draft, tags })} /></div>
      <div><label htmlFor="deploy-recipe-requires">运行依赖</label>
        <Select id="deploy-recipe-requires" className="w-full" mode="tags" value={draft.requires} tokenSeparators={[",", "，"]}
          onChange={(requires: string[]) => onChange({ ...draft, requires })} /></div>
    </div>
    <section className="deployment-recipe-box">
      <h3>新建部署目标时预填的参数</h3>
      <div className="deployment-form-grid">
        {field("targetName", "默认目标名称")}
        {field("remotePath", "默认部署根目录")}
        {field("artifactPath", "默认远端制品路径")}
        {field("healthCommand", "默认健康检查命令")}
      </div>
    </section>
    <label>使用说明（Markdown）<Input.TextArea rows={5} value={draft.guide}
      onChange={(event) => onChange({ ...draft, guide: event.target.value })} /></label>
  </div>;
}

export function RecipeDialog({ initial, builtin, creating, busy, applyDisabled, onSave, onReset, onDelete, onClone, onApply, onClose }: Props) {
  const [modal, modalContext] = Modal.useModal();
  const [tab, setTab] = useState<Tab>(creating ? "edit" : "view");
  const [draft, setDraft] = useState(initial);
  const [source, setSource] = useState(() => recipeSource(initial));
  const [showDefault, setShowDefault] = useState(false);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState(false);
  const customized = Boolean(builtin && recipeSource(initial) !== recipeSource(builtin));
  const dirty = recipeSource(draft) !== recipeSource(initial) || source !== recipeSource(draft);
  const viewed = showDefault && builtin ? builtin : draft;
  const stages = RECIPE_STAGES[viewed.engine];

  function readSource() {
    const next = parseRecipeSource(source);
    if (!creating && next.key !== initial.key) throw new Error("已有配方的标识不可修改，可另存为新配方");
    return next;
  }

  function update(next: RecipePreset) {
    setDraft(next);
    setSource(recipeSource(next));
    setError("");
  }

  function changeTab(next: Tab) {
    try {
      if (tab === "source" && source !== recipeSource(draft)) update(readSource());
      if (next !== "view") setShowDefault(false);
      setCopied(false);
      setError("");
      setTab(next);
    } catch (failure) {
      setError(getErrorMessage(failure));
    }
  }

  async function save() {
    setError("");
    try {
      await onSave(tab === "source" ? readSource() : validateRecipe(draft));
    } catch (failure) {
      setError(getErrorMessage(failure));
    }
  }

  async function copy() {
    try {
      await navigator.clipboard.writeText(recipeSource(viewed));
      setCopied(true);
    } catch (failure) {
      setError(getErrorMessage(failure));
    }
  }

  function close() {
    if (busy) return;
    if (!dirty) { onClose(); return; }
    modal.confirm({ title: "放弃未保存的配方修改？", okText: "放弃修改", cancelText: "继续编辑", onOk: onClose });
  }

  function clone() {
    try {
      onClone(tab === "source" && source !== recipeSource(draft) ? readSource() : draft);
    } catch (failure) {
      setError(getErrorMessage(failure));
    }
  }

  return (
    <Modal open centered width={880} className="deployment-modal deployment-recipe-dialog"
      mask={{ closable: false }} keyboard={!busy} closable={!busy} onCancel={close}
      title={<Space wrap><BookOpen size={18} />{creating ? "新建部署配方" : `配方 · ${initial.key}`}
        {!creating && <Tag color={customized ? "gold" : builtin ? "default" : "blue"}>
          {customized ? "已定制" : builtin ? "内置默认" : "自定义"}
        </Tag>}</Space>}
      styles={{ body: { maxHeight: "calc(90vh - 185px)", overflowY: "auto" } }}
      footer={<div className="deployment-recipe-footer">
        <Space wrap>
          {customized && <Button disabled={busy} onClick={onReset}>恢复内置默认</Button>}
          {!creating && <Button disabled={busy} icon={<Copy size={14} />} onClick={clone}>另存为新配方</Button>}
          {!creating && !builtin && <Button danger disabled={busy} onClick={onDelete}>删除配方</Button>}
        </Space>
        <Space wrap>
          <Button disabled={busy} onClick={close}>关闭</Button>
          {tab === "view" && !creating ? <>
            <Button disabled={busy} icon={<Pencil size={14} />} onClick={() => changeTab("edit")}>修改配置</Button>
            <Button type="primary" disabled={busy || applyDisabled || dirty} icon={<Rocket size={14} />} onClick={() => onApply(viewed)}>
              {showDefault ? "套用内置默认" : "套用此配方"}
            </Button>
            {dirty && <Button type="primary" loading={busy} icon={<Save size={14} />} onClick={() => void save()}>保存配方配置</Button>}
          </> : <Button type="primary" loading={busy} icon={<Save size={14} />} onClick={() => void save()}>保存配方配置</Button>}
        </Space>
      </div>}>
      {modalContext}
      <Segmented<Tab> value={tab} disabled={busy} onChange={changeTab} options={[
        { value: "view", label: "配方详情", disabled: creating },
        { value: "edit", label: "可视化配置" },
        { value: "source", label: "YAML / Markdown 源码" },
      ]} />
      {error && <Alert className="mt-3" type="error" showIcon message={error} />}
      <div className="deployment-recipe-pane">
        {tab === "view" && <>
          {dirty && <Alert type="warning" showIcon message="存在未保存的配置，保存后即可套用。" />}
          {customized && <Alert type="info" showIcon message={showDefault ? "正在查看出厂默认配置" : "当前显示配方配置"}
            action={<Button onClick={() => { setShowDefault(!showDefault); setCopied(false); }}>{showDefault ? "查看当前配置" : "查看内置默认"}</Button>} />}
          <section className="deployment-recipe-box">
            <h3>{viewed.description}</h3>
            <Space wrap>
              <Tag>{viewed.engine}</Tag>
              {viewed.tags.map((tag) => <Tag key={tag}>{tag}</Tag>)}
            </Space>
            {viewed.requires.length > 0 && <p>运行依赖 · {viewed.requires.join("、")}</p>}
          </section>
          <div className="deployment-recipe-box">
            <div className="deployment-recipe-footer"><h3>Frontmatter 配方配置</h3><Button size="small" icon={<Copy size={14} />} onClick={() => void copy()}>
              {copied ? "已复制" : "复制源码"}
            </Button></div>
            <pre className="deployment-console">{recipeSource({ ...viewed, guide: "" }).trimEnd()}</pre>
          </div>
          {viewed.guide && <section className="deployment-recipe-box"><h3>使用说明</h3>
            <ReactMarkdown skipHtml disallowedElements={["a", "img"]} unwrapDisallowed>{viewed.guide}</ReactMarkdown>
          </section>}
          <section className="deployment-recipe-box">
            <h3>执行阶段</h3>
            <p><strong>发布准备</strong> · 创建版本目录，有制品路径时复制制品。</p>
            <p><strong>发布</strong> · {stages.release}</p>
            <p><strong>健康检查</strong> · {viewed.healthCommand ? "按目标配置运行健康检查。" : "套用后可配置健康检查。"}</p>
            <p><strong>回滚</strong> · {stages.rollback}</p>
          </section>
        </>}
        {tab === "edit" && <fieldset disabled={busy} className="m-0 min-w-0 border-0 p-0">
          <RecipeForm draft={draft} locked={!creating} onChange={(next) => { if (!busy) update(next); }} />
        </fieldset>}
        {tab === "source" && <>
          <Alert type="info" message="在 YAML 中修改目标默认参数，在分隔线下方填写 Markdown 说明。部署执行阶段由所选部署方式提供。"
            action={<Button disabled={busy} onClick={() => changeTab("edit")}>校验并同步到表单</Button>} />
          <Input.TextArea aria-label="配方源码" rows={16} value={source} disabled={busy} spellCheck={false}
            className="font-mono" onChange={(event) => { setSource(event.target.value); setError(""); }} />
        </>}
      </div>
    </Modal>
  );
}
