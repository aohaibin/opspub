import { parse, stringify } from "yaml";
import type { DeployTargetInput } from "@/types";

export const RECIPES = [
  { value: "1panel-app", description: "1Panel 应用包，按 Compose 目录约定发布", tags: ["1Panel", "Docker"] },
  { value: "custom-script", description: "通用发布方案，使用 releases/current 切换版本", tags: ["通用"] },
  { value: "docker-compose", description: "复制制品并执行 Docker Compose 构建与更新", tags: ["Docker"] },
  { value: "node-pm2", description: "Node 应用安装依赖后由 PM2 重载", tags: ["Node.js", "后端"] },
  { value: "static-nginx", description: "将前端静态资源发布到 Nginx 站点", tags: ["静态站点", "前端"] },
  { value: "static-openresty", description: "发布 OpenResty 静态站点并重载配置", tags: ["静态站点", "前端"] },
  { value: "systemd-binary", description: "发布由 systemd 托管的 Java、Go 或其他二进制应用", tags: ["systemd", "后端"] },
] as const;

export const RECIPE_OPTIONS = RECIPES.map(({ value }) => ({ value, label: value }));
export const TARGET_DEFAULTS = { recipe: "docker-compose", remotePath: "/opt/apps/my-app" } as const;

export type RecipeKind = typeof RECIPES[number]["value"];
export interface RecipePreset {
  key: string;
  engine: RecipeKind;
  description: string;
  tags: string[];
  requires: string[];
  targetName: string;
  remotePath: string;
  artifactPath: string;
  healthCommand: string;
  guide: string;
}

export const RECIPE_CONFIG_KEY = "deployment.recipe_presets";

// 详情描述当前部署执行器的步骤，避免把原型里的示例脚本当成实际发布流程。
export const RECIPE_STAGES: Record<RecipeKind, { requires: string[]; release: string; rollback: string }> = {
  "1panel-app": { requires: ["Docker Compose"], release: "在版本目录执行 Docker Compose 构建与启动，然后切换 current。", rollback: "切回上一个版本，再运行 Docker Compose。" },
  "custom-script": { requires: [], release: "将 current 链接切换至新版本目录。", rollback: "将 current 链接切回上一个版本。" },
  "docker-compose": { requires: ["Docker Compose"], release: "在版本目录执行 Docker Compose 构建与启动，然后切换 current。", rollback: "切回上一个版本，再运行 Docker Compose。" },
  "node-pm2": { requires: ["npm", "PM2"], release: "安装生产依赖，切换 current，再重载或启动 PM2 应用。", rollback: "切回上一个版本，再重载 PM2 应用。" },
  "static-nginx": { requires: ["nginx"], release: "切换 current，校验 Nginx 配置并重载。", rollback: "切回上一个版本，校验配置并重载 Nginx。" },
  "static-openresty": { requires: ["nginx（OpenResty 入口）"], release: "切换 current，通过 nginx 入口校验配置并重载。", rollback: "切回上一个版本，通过 nginx 入口校验配置并重载。" },
  "systemd-binary": { requires: ["systemd", "sudo"], release: "切换 current，重启与部署目标同名的 systemd 服务。", rollback: "切回上一个版本，再重启对应服务。" },
};

const BUILTIN_TARGET_DEFAULTS: Record<RecipeKind, Pick<RecipePreset, "targetName" | "remotePath">> = {
  "1panel-app": { targetName: "1panel-app-svc", remotePath: "/opt/1panel/apps/custom/opspub" },
  "custom-script": { targetName: "custom-hook-app", remotePath: "/opt/opspub/apps/custom-app" },
  "docker-compose": { targetName: "compose-stack-svc", remotePath: "/opt/opspub/stacks/compose-svc" },
  "node-pm2": { targetName: "node-api-pm2", remotePath: "/opt/opspub/apps/node-api" },
  "static-nginx": { targetName: "web-static-nginx", remotePath: "/var/www/opspub-web" },
  "static-openresty": { targetName: "web-edge-openresty", remotePath: "/opt/opspub/sites/edge-web" },
  "systemd-binary": { targetName: "backend-systemd-svc", remotePath: "/opt/opspub/services/api-bin" },
};

export const BUILTIN_RECIPES: RecipePreset[] = RECIPES.map(({ value, description, tags }) => ({
  key: value,
  engine: value,
  description,
  tags: [...tags],
  requires: RECIPE_STAGES[value].requires,
  ...BUILTIN_TARGET_DEFAULTS[value],
  artifactPath: "",
  healthCommand: "",
  guide: "",
}));

export function newRecipe(): RecipePreset {
  const engine = TARGET_DEFAULTS.recipe;
  return {
    key: "",
    engine,
    description: "",
    tags: [],
    requires: [...RECIPE_STAGES[engine].requires],
    targetName: "",
    remotePath: TARGET_DEFAULTS.remotePath,
    artifactPath: "",
    healthCommand: "",
    guide: "",
  };
}

export function recipeTarget(recipe: RecipePreset): Partial<DeployTargetInput> {
  return {
    recipe: recipe.engine,
    name: recipe.targetName,
    remotePath: recipe.remotePath,
    artifactPath: recipe.artifactPath,
    healthCommand: recipe.healthCommand,
  };
}

export function validateRecipe(value: unknown): RecipePreset {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("配方必须是一个 YAML 对象");
  const input = value as Record<string, unknown>;
  const fields = ["key", "engine", "description", "tags", "requires", "targetName", "remotePath", "artifactPath", "healthCommand", "guide"];
  if (Object.keys(input).some((key) => !fields.includes(key))) throw new Error("存在未知配置字段，请参照默认配方的源码");
  function field(key: string, limit: number) {
    const value = input[key] ?? "";
    if (typeof value !== "string" || new TextEncoder().encode(value.trim()).length > limit) {
      throw new Error(`${key} 必须为文本，且不能超过 ${limit} 字节`);
    }
    return value.trim();
  }
  function labels(key: string) {
    const values = input[key] ?? [];
    if (!Array.isArray(values) || values.length > 20 ||
      !values.every((item: unknown): item is string => typeof item === "string" && item.trim().length > 0 && item.length <= 64 && !/[,\r\n]/.test(item))) {
      throw new Error(`${key} 须为列表，最多 20 项，每项最多 64 字且不能包含逗号或换行`);
    }
    return [...new Set(values.map((item) => item.trim()))];
  }
  const key = field("key", 64);
  if (!/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(key)) throw new Error("配方标识须为小写字母、数字或连字符");
  const engine = RECIPES.find(({ value }) => value === input.engine)?.value;
  if (!engine) throw new Error("请选择支持的部署方式");
  const description = field("description", 600);
  if (!description) throw new Error("请输入配方描述");
  const targetName = field("targetName", 80);
  const remotePath = field("remotePath", 240);
  const artifactPath = field("artifactPath", 240);
  for (const path of [remotePath, ...(artifactPath ? [artifactPath] : [])]) {
    if (!path.startsWith("/") || path.includes("..") || /[\u0000-\u001f\u007f]/.test(path)) {
      throw new Error("部署目录和远端制品须为不含 .. 的 Linux 绝对路径");
    }
  }
  const healthCommand = field("healthCommand", 500);
  if (/[\r\n]/.test(healthCommand)) throw new Error("健康检查命令须为单行");
  return { key, engine, description, tags: labels("tags"), requires: labels("requires"), targetName, remotePath, artifactPath, healthCommand, guide: field("guide", 16000) };
}

export function recipeSource({ guide, ...metadata }: RecipePreset) {
  return `---\n${stringify(metadata, { lineWidth: 0 })}---\n\n${guide}\n`;
}

export function parseRecipeSource(source: string): RecipePreset {
  if (source.length > 24000) throw new Error("配方源码过长");
  const match = source.match(/^---[ \t]*\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)([\s\S]*)$/);
  if (!match) throw new Error("请在两行 --- 之间填写 YAML 配置，说明写在第二行 --- 之后");
  const parsed: unknown = parse(match[1], { maxAliasCount: 0, schema: "core" });
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) throw new Error("YAML 配置必须是对象");
  if (Object.prototype.hasOwnProperty.call(parsed, "guide")) throw new Error("说明请写在 YAML 配置之后");
  return validateRecipe({ ...parsed, guide: match[2] });
}
