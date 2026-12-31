import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs, isDeepStrictEqual } from "node:util";

const artifacts = {
  "OpsPub-Setup.exe": "x64-setup.exe",
  "OpsPub-aarch64.dmg": "aarch64.dmg",
  "OpsPub-x64.dmg": "x64.dmg",
  "OpsPub-amd64.deb": "amd64.deb",
  "OpsPub-x86_64.AppImage": "amd64.AppImage",
};
const files = Object.keys(artifacts);
const pages = ["index", "download", "changelog", "compare", "privacy", "404", "docs"];
const readJson = async (path) => JSON.parse(await readFile(path, "utf8"));

function release({ version, tag, publishedAt, notes }) {
  if (!/^\d+\.\d+\.\d+$/.test(version) || tag !== "v" + version ||
      !/^\d{4}-\d\d-\d\dT.*Z$/.test(publishedAt) || !Number.isFinite(Date.parse(publishedAt)) ||
      typeof notes !== "string" || !notes.trim()) {
    throw new Error("无效的发布版本、日期或更新说明：" + tag);
  }
  return { version, tag, publishedAt, notes };
}

async function measure(path) {
  const hash = createHash("sha256");
  let bytes = 0;
  for await (const chunk of createReadStream(path)) {
    bytes += chunk.length;
    hash.update(chunk);
  }
  if (!bytes) throw new Error("空安装包：" + path);
  return { bytes, sha256: hash.digest("hex").toUpperCase() };
}

function dateOf(entry) {
  // 和国内官网显示的发布日期一致，不依赖发版机器时区。
  return new Date(Date.parse(entry.publishedAt) + 8 * 3600000).toISOString().slice(0, 10);
}

function renderEntry(entry, latest) {
  const items = entry.notes.split(/\r?\n/).map(line => line.trim()).filter(Boolean)
    .map(line => line.replace(/^\d+[、.]\s*/, "").replaceAll("&", "&amp;")
      .replaceAll("<", "&lt;").replaceAll(">", "&gt;"))
    .map(line => `              <li>${line}</li>`).join("\n");
  const badge = latest ? ' <span class="status-pill ok">最新稳定版</span>' : "";
  const button = latest ? `\n            <a href="download.html" class="btn-secondary btn-sm">下载 ${entry.tag}</a>` : "";
  return `        <article class="release-entry${latest ? "" : " is-past"}" id="${entry.tag}">
          <div class="release-head">
            <div>
              <h2 class="release-ver">${entry.tag}${badge}</h2>
              <div class="release-date">${dateOf(entry)}</div>
            </div>${button}
          </div>
          <div class="release-card prose">
            <ul>
${items}
            </ul>
          </div>
        </article>`;
}

// 只替换约定的展示字段。模板变更导致字段缺失时中止，不发布部分更新的站点。
export function renderPage(page, source, manifest) {
  const { version, tag, packages, history } = manifest;
  const size = file => (packages[file].bytes / 1048576).toFixed(2) + " MB";
  const windows = size(files[0]);
  function swap(html, pattern, value, count = 1) {
    let hits = 0;
    const result = html.replace(pattern, (...args) => {
      hits++;
      return typeof value === "function" ? value(...args) : value;
    });
    if (hits !== count) throw new Error(`${page}.html 模板不匹配：${pattern} (${hits}/${count})`);
    return result;
  }

  let html = swap(source, /(?<=<span class="brand-ver">)[^<]+/g, tag);
  html = swap(html, /(?<=assets\/js\/main\.js\?v=)[\d.]+/g, version);
  // 不替换部署示例、文档中的路径或手写历史记录。
  const counts = { index: 4, download: 7, changelog: 2, compare: 1, privacy: 1, "404": 2, docs: 0 };
  const [head, ...rest] = page === "changelog" ? html.split("</head>") : [html];
  html = swap(head, /(?<=下载客户端 |查看 |下载 OpsPub AI |下载 OpsPub |下载本地客户端 |获取 |下载 |安装包 \(|发行包 \(|OpsPub AI |最新版本 <strong>)v\d+\.\d+\.\d+/g, tag, counts[page]);
  if (rest.length) html += "</head>" + rest.join("</head>");
  if (page === "index" || page === "download") {
    html = swap(html, /(?<="softwareVersion": ")[^"]+/g, version);
    html = swap(html, /(?<=64-bit 安装包 · )[\d.]+ MB/g, windows);
    const seen = new Set();
    const block = page === "index"
      ? /<a href="download\/[^"]+" class="pkg-pill">.*?<\/a>/g
      : /<div class="dl-card(?: is-wide)?">[\s\S]*?<\/a>/g;
    html = swap(html, block, card => {
      const file = card.match(/href="download\/([^"]+)"/)?.[1];
      if (!files.includes(file) || seen.has(file)) throw new Error("下载链接异常：" + file);
      seen.add(file);
      card = swap(card, /(?<=class="(?:dl|pkg)-size">)[^<]+/g, size(file));
      if (page === "download") {
        if (!card.includes(">" + file + "</code>")) throw new Error("卡片文件名与链接不一致：" + file);
        card = swap(card, /(?<=SHA256: )[^<]+/g, packages[file].sha256);
        card = swap(card, /(?<=data-copy-text=")[^"]+/g, packages[file].sha256);
      }
      return card;
    }, files.length);
    if (page === "index") {
      html = swap(html, /(?<=class="fact-value">)[\d.]+ MB/g, windows);
    } else {
      html = swap(html, /(?<=发布于 )\d{4}-\d\d-\d\d/g, dateOf(manifest));
      if (!html.includes('href="download/OpsPub-Setup.exe" class="btn-primary" id="detectedDlBtn"')) {
        throw new Error("默认推荐下载链接不正确");
      }
    }
  }
  if (page === "changelog") {
    const entries = [manifest, ...history].map((item, i) => renderEntry(item, i === 0)).join("\n\n");
    const newline = source.includes("\r\n") ? "\r\n" : "\n";
    html = swap(html, /<!-- opspub:releases -->[\s\S]*?<!-- \/opspub:releases -->/g,
      ("<!-- opspub:releases -->\n" + entries + "\n        <!-- /opspub:releases -->").replaceAll("\n", newline));
    const versions = [...html.matchAll(/<h2 class="release-ver">(v[\d.]+)/g)].map(match => match[1]);
    if (versions[0] !== tag || new Set(versions).size !== versions.length ||
        html.split('class="status-pill ok">最新稳定版').length !== 2) {
      throw new Error("更新日志版本重复或最新标识异常");
    }
  }
  return html;
}

export async function syncWebsite({ site, tag, assets, previous, check = false, preflight }) {
  if (preflight && (!assets || check)) throw new Error("--preflight 需要 --assets 且不能同时使用 --check");
  const download = join(site, "download");
  const manifestPath = join(download, "version.json");
  const old = await readJson(manifestPath);
  const update = await readJson(preflight ?? join(download, "update.json"));
  const current = release({ tag, version: update.version, publishedAt: update.pub_date, notes: update.notes });
  if (!isDeepStrictEqual(old.files, files)) throw new Error("原清单安装包列表异常");
  const same = old.tag === tag;
  if (!assets && (!same || !old.packages)) throw new Error("首次生成或版本升级必须指定 --assets 原始发布包目录");
  if (same && !isDeepStrictEqual(current, release(old))) throw new Error("同版本发布信息与 update.json 不一致");

  const byVersion = new Map();
  for (const entry of [...(old.history ?? []), ...(previous ? [await readJson(previous)] : []), old]) {
    const item = release(entry);
    if (item.tag === tag) continue;
    if (item.version.localeCompare(current.version, "en", { numeric: true }) >= 0) {
      throw new Error("不能用旧版本覆盖官网：" + item.tag);
    }
    byVersion.set(item.tag, item);
  }
  const history = [...byVersion.values()].sort((a, b) => b.version.localeCompare(a.version, "en", { numeric: true }));
  const packages = {};
  for (const file of files) {
    const original = assets && await measure(join(assets, `OpsPub_${current.version}_${artifacts[file]}`));
    const actual = preflight ? original : await measure(join(download, file));
    if (original && !isDeepStrictEqual(actual, original)) throw new Error("安装包与发布归档不一致：" + file);
    if (same && old.packages && !isDeepStrictEqual(old.packages[file], actual)) {
      throw new Error("安装包与已发布的 SHA-256 或大小不一致：" + file);
    }
    packages[file] = actual;
  }
  const manifest = { ...current, files, packages, history };
  const script = await readFile(join(site, "assets/js/main.js"), "utf8");
  if (!script.includes("function releaseTag()") || /(?:下载|更新日志|heroBtn|desc =).*v\d+\.\d+\.\d+|\d+\.\d+ MB/.test(script)) {
    throw new Error("main.js 尚未适配官网版本清单或含固定下载信息");
  }
  const changes = new Map();
  for (const page of pages) {
    const path = join(site, page + ".html");
    const source = await readFile(path, "utf8");
    if (page === "changelog") {
      // 若旧清单丢失历史字段，不能把官网上仍存在的日志直接覆盖掉。
      for (const [, id] of source.matchAll(/<article class="release-entry[^"]*" id="(v[\d.]+)"/g)) {
        if (id !== tag && !byVersion.has(id)) throw new Error("清单缺少已有历史版本：" + id);
      }
    }
    const rendered = renderPage(page, source, manifest);
    if (rendered !== source) changes.set(path, rendered);
  }
  if (!isDeepStrictEqual(old, manifest)) changes.set(manifestPath, JSON.stringify(manifest, null, 2) + "\n");
  if (check && changes.size) throw new Error("官网发布信息不一致：" + [...changes.keys()].join(", "));
  // 先完成全部校验和渲染，最后写清单，避免模板异常导致历史记录丢失。
  if (preflight) return { tag, preflight: "ok", pages: pages.length };
  for (const [path, content] of changes) await writeFile(path, content, "utf8");
  return { tag, pages: pages.length, packages, history: history.map(item => item.tag), changed: [...changes.keys()] };
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  const { values } = parseArgs({ options: {
    site: { type: "string" }, tag: { type: "string" }, assets: { type: "string" },
    previous: { type: "string" }, check: { type: "boolean" }, preflight: { type: "string" },
  } });
  if (!values.site || !values.tag) throw new Error("需要 --site 官网根目录 --tag vX.Y.Z");
  console.log(JSON.stringify(await syncWebsite(values), null, 2));
}
