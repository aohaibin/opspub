import { useEffect, useRef, useState } from "react";
import { Alert, Button, Modal, Space, Tag, message } from "antd";
import { BookOpen, FileCode2, Plus, RotateCcw } from "lucide-react";
import { configApi } from "@/lib/api/config";
import { getErrorCode, getErrorMessage } from "@/lib/api/client";
import type { DeployTargetInput } from "@/types";
import { RecipeDialog } from "./RecipeDialog";
import { BUILTIN_RECIPES, newRecipe, recipeSource, recipeTarget, RECIPE_CONFIG_KEY, validateRecipe, type RecipePreset } from "./recipes";

const defaults = new Map(BUILTIN_RECIPES.map((recipe) => [recipe.key, recipe]));

async function loadRecipes(): Promise<RecipePreset[]> {
  const raw = await configApi.get(RECIPE_CONFIG_KEY).catch((error: unknown) => {
    if (getErrorCode(error) === "NOT_FOUND") return "[]";
    throw error;
  });
  const saved: unknown = JSON.parse(raw);
  if (!Array.isArray(saved)) throw new Error("已保存的配方配置格式无效");
  return saved.map(validateRecipe);
}

export function RecipeLibrary({ applyDisabled, onApply }: {
  applyDisabled: boolean;
  onApply: (values: Partial<DeployTargetInput>) => void;
}) {
  const [modal, modalContext] = Modal.useModal();
  const [saved, setSaved] = useState<RecipePreset[]>([]);
  const [editor, setEditor] = useState<{ id: string; recipe: RecipePreset; creating: boolean } | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState("");
  const [busy, setBusy] = useState(false);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const pending = useRef(false);

  useEffect(() => {
    let active = true;
    loadRecipes().then((items) => {
      if (active) setSaved(items);
    }).catch((error: unknown) => {
      if (active) setLoadError(getErrorMessage(error));
    }).finally(() => {
      if (active) setLoading(false);
    });
    return () => { active = false; };
  }, [loadAttempt]);

  const overrides = new Map(saved.map((recipe) => [recipe.key, recipe]));
  const customCount = saved.filter(({ key }) => defaults.has(key)).length;
  const recipes = [
    ...BUILTIN_RECIPES.map((recipe) => overrides.get(recipe.key) ?? recipe),
    ...saved.filter(({ key }) => !defaults.has(key)),
  ];

  function open(recipe: RecipePreset, creating = false) {
    setEditor({ id: crypto.randomUUID(), recipe, creating });
  }

  async function persist(mutate: (current: RecipePreset[]) => RecipePreset[]) {
    if (pending.current) return false;
    pending.current = true;
    setBusy(true);
    try {
      const current = await loadRecipes();
      const next = mutate(current);
      await configApi.set(RECIPE_CONFIG_KEY, JSON.stringify(next));
      setSaved(next);
      return true;
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }

  async function save(recipe: RecipePreset) {
    const builtin = defaults.get(recipe.key);
    const changed = await persist((current) => {
      if (editor?.creating && (builtin || current.some(({ key }) => key === recipe.key))) {
        throw new Error("配方标识已存在，请使用其他名称");
      }
      const others = current.filter(({ key }) => key !== recipe.key);
      return builtin && recipeSource(builtin) === recipeSource(recipe) ? others : [...others, recipe];
    });
    if (!changed) return;
    open(recipe);
    message.success("配方配置已保存");
  }

  function confirmRemoval(action: "reset-all" | "reset" | "delete", key?: string) {
    modal.confirm({
      title: action === "reset-all" ? "恢复全部内置配方？" : action === "reset" ? "恢复内置默认配方？" : "删除此自定义配方？",
      content: "已保存的部署目标保留创建时的配置。",
      okText: action === "delete" ? "删除" : "恢复默认",
      cancelText: "取消",
      okButtonProps: { danger: action === "delete" },
      onOk: async () => {
        try {
          const changed = await persist((current) => current.filter((recipe) =>
            action === "reset-all" ? !defaults.has(recipe.key) : recipe.key !== key));
          if (!changed) return;
          const builtin = key ? defaults.get(key) : undefined;
          if (action === "reset" && builtin) open(builtin);
          if (action === "delete") setEditor(null);
          message.success(action === "delete" ? "配方已删除" : "已恢复内置默认配置");
        } catch (error) {
          message.error(getErrorMessage(error));
          throw error;
        }
      },
    });
  }

  const current = editor && defaults.get(editor.recipe.key);
  return (
    <section className="deployment-section" aria-label="部署配方">
      {modalContext}
      <div className="deployment-section-title">
        <BookOpen size={17} aria-hidden /><h2>部署配方</h2><Tag>{recipes.length} 个模板</Tag>
        {customCount > 0 && <Tag color="gold">{customCount} 个内置配方已定制</Tag>}
        <Space wrap className="deployment-section-action">
          {customCount > 0 && <Button icon={<RotateCcw size={15} />} disabled={loading || busy || Boolean(loadError)}
            onClick={() => confirmRemoval("reset-all")}>恢复全部默认</Button>}
          <Button icon={<Plus size={15} />} disabled={loading || busy || Boolean(loadError)}
            onClick={() => open(newRecipe(), true)}>新建配方</Button>
        </Space>
      </div>
      {loadError && <Alert type="error" showIcon message="配方配置加载失败" description={loadError}
        action={<Button onClick={() => { setLoadError(""); setLoading(true); setLoadAttempt((attempt) => attempt + 1); }}>重试</Button>} />}
      <div className="deployment-recipe-grid">
        {recipes.map((recipe) => {
          const builtin = defaults.has(recipe.key);
          const customized = builtin && overrides.has(recipe.key);
          return (
            <button key={recipe.key} type="button" className="deployment-recipe-card"
              disabled={loading || busy || Boolean(loadError)} onClick={() => open(recipe)}>
              <strong><FileCode2 size={15} aria-hidden />{recipe.key}</strong>
              <span><Tag color={customized ? "gold" : builtin ? "default" : "blue"}>
                {customized ? "已定制" : builtin ? "内置默认" : "自定义"}
              </Tag></span>
              <span>{recipe.description}</span>
              <span className="deployment-recipe-tags">{recipe.tags.map((tag) => <Tag key={tag}>{tag}</Tag>)}</span>
            </button>
          );
        })}
      </div>
      {editor && <RecipeDialog key={editor.id} initial={editor.recipe} builtin={current || undefined}
        creating={editor.creating} busy={busy} applyDisabled={applyDisabled}
        onClose={() => setEditor(null)} onSave={save}
        onReset={() => confirmRemoval("reset", editor.recipe.key)}
        onDelete={() => confirmRemoval("delete", editor.recipe.key)}
        onClone={(recipe) => open({ ...recipe, key: "" }, true)}
        onApply={(recipe) => { setEditor(null); onApply(recipeTarget(recipe)); }} />}
    </section>
  );
}
