import test from "node:test";
import assert from "node:assert/strict";
import { copyFile, mkdir, mkdtemp, readFile, writeFile, unlink, rm } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { renderPage, syncWebsite } from "./sync-website-release.mjs";

test("更新版本不改动手册中的示例路径，缺少字段则拒绝生成", () => {
  const source = '<span class="brand-ver">v0.1.1</span> 20261115_v0.1.1 <script src="assets/js/main.js?v=0.2.0"></script>';
  const data = { tag: "v0.1.4", version: "0.1.4", packages: { "OpsPub-Setup.exe": { bytes: 1024 } } };
  assert.equal(renderPage("docs", source, data), source.replace(">v0.1.1", ">v0.1.4").replace("0.2.0", "0.1.4"));
  assert.throws(() => renderPage("docs", source.replace("brand-ver", "invalid"), data), /模板不匹配/);
});

// 官网独立于源码仓。只复制页面和清单，不在真实官网上构造异常发布。
const root = process.env.OPSPUB_TEST_WEBSITE;
test("使用实际官网模板模拟升级、重新生成和发布失败", { skip: !root }, async t => {
  const site = await mkdtemp(join(tmpdir(), "opspub-site-"));
  t.after(() => rm(site, { recursive: true, force: true }));
  const download = join(site, "download");
  const assets = join(site, "archive");
  await mkdir(download);
  await mkdir(assets);
  await mkdir(join(site, "assets/js"), { recursive: true });
  for (const file of ["index.html", "download.html", "changelog.html", "compare.html", "privacy.html",
    "docs.html", "404.html", "assets/js/main.js", "download/version.json"]) {
    await copyFile(join(root, file), join(site, file));
  }
  const path = join(download, "version.json");
  const old = JSON.parse(await readFile(path, "utf8"));
  const version = old.version.replace(/\d+$/, patch => String(Number(patch) + 1));
  const options = { site, assets, tag: "v" + version };
  const update = join(download, "update.json");
  await writeFile(update, JSON.stringify({ version, pub_date: "2026-12-31T16:30:00Z", notes: "1、改进 <script> & 导出\n2、修复显示" }));
  const suffix = ["x64-setup.exe", "aarch64.dmg", "x64.dmg", "amd64.deb", "amd64.AppImage"];
  for (const [i, file] of old.files.entries()) {
    await writeFile(join(assets, `OpsPub_${version}_${suffix[i]}`), "test-" + i);
  }
  const before = await readFile(path, "utf8");
  assert.equal((await syncWebsite({ ...options, preflight: update })).preflight, "ok");
  assert.equal(await readFile(path, "utf8"), before);
  await assert.rejects(syncWebsite(options), /ENOENT/);
  for (const [i, file] of old.files.entries()) await writeFile(join(download, file), "test-" + i);
  await assert.rejects(syncWebsite({ ...options, tag: old.tag }), /无效的发布版本/);
  await assert.rejects(syncWebsite({ ...options, check: true }), /发布信息不一致/);
  assert.equal(await readFile(path, "utf8"), before);
  const result = await syncWebsite(options);
  assert.deepEqual(result.history, [old.tag, ...old.history.map(item => item.tag)]);
  assert.deepEqual((await syncWebsite(options)).changed, []);
  assert.deepEqual((await syncWebsite({ ...options, check: true })).changed, []);
  const log = await readFile(join(site, "changelog.html"), "utf8");
  assert.match(log, /改进 &lt;script&gt; &amp; 导出/);
  assert.equal(log.match(/最新稳定版/g).length, 1);
  assert.ok(log.includes('class="release-ver">' + old.tag + "</h2>"));
  assert.ok(log.includes("2027-01-01"));
  const page = join(site, "download.html");
  const html = await readFile(page, "utf8");
  for (const { sha256 } of Object.values(result.packages)) {
    assert.ok(html.includes("SHA256: " + sha256));
    assert.ok(html.includes('data-copy-text="' + sha256 + '"'));
  }
  await writeFile(page, html.replace('data-copy-text="', 'data-copy-text="bad'));
  await assert.rejects(syncWebsite({ ...options, check: true }), /发布信息不一致/);
  await syncWebsite(options);
  const installer = join(download, old.files[0]);
  await writeFile(installer, "bad-00");
  await assert.rejects(syncWebsite(options), /与发布归档不一致/);
  await assert.rejects(syncWebsite({ ...options, assets: undefined }), /SHA-256/);
  await unlink(installer);
  await assert.rejects(syncWebsite(options), /ENOENT/);
});
