import { execFileSync } from "node:child_process";
import { closeSync, openSync, readFileSync, readSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = fileURLToPath(new URL("../", import.meta.url));
const schema = "src-tauri/src/database/schema.rs";
const git = (...args) => execFileSync("git", ["-C", root, ...args], { encoding: "utf8" }).trim();

export function schemaVersion(source) {
  const match = source.match(/^\s*pub const SCHEMA_VERSION:\s*i32\s*=\s*(\d+);/m);
  if (!match) throw new Error("无法识别 SCHEMA_VERSION");
  return Number(match[1]);
}

export function assertCompatible(candidate, previous, working, local) {
  if (candidate < previous) throw new Error("发布版本不能回退数据库结构");
  if (candidate !== working) throw new Error("待发布提交和工作区的数据库版本不一致");
  if (local != null && candidate < local) {
    throw new Error("本机数据库 v" + local + " 高于待发布版本支持的 v" + candidate);
  }
}

// 本机预检只读 SQLite 文件头；有待合并日志时不能用主文件推断版本。
export function localVersion(file) {
  const checkJournal = () => {
    for (const suffix of ["-wal", "-journal"]) {
      if (statSync(file + suffix, { throwIfNoEntry: false })?.size) {
        throw new Error("数据库存在未合并日志，请正常退出应用后再检查，不要删除日志。");
      }
    }
  };
  checkJournal();
  const fd = openSync(file, "r");
  const header = Buffer.alloc(64);
  try {
    if (readSync(fd, header, 0, 64, 0) !== 64 || header.toString("latin1", 0, 16) !== "SQLite format 3\0") {
      throw new Error("无法识别 SQLite 文件头");
    }
  } finally {
    closeSync(fd);
  }
  checkJournal();
  return header.readUInt32BE(60);
}

function main() {
  const ref = process.argv[2] ?? "HEAD";
  if (process.argv.length > 3 || !/^(HEAD|v\d+\.\d+\.\d+)$/.test(ref)) throw new Error("参数应为 HEAD 或 vX.Y.Z");
  if (git("rev-parse", "--is-shallow-repository") !== "false") throw new Error("需要完整版本历史");
  const target = ref === "HEAD" ? ref : "refs/tags/" + ref;
  const version = JSON.parse(git("show", target + ":package.json")).version;
  if (ref !== "HEAD" && ref !== "v" + version) throw new Error("标签与应用版本不一致");
  const previous = git("tag", "--sort=-version:refname", "--list", "v*").split(/\r?\n/)
    .find(t => /^v\d+\.\d+\.\d+$/.test(t) && t !== "v" + version);
  const candidate = schemaVersion(git("show", target + ":" + schema));
  const baseline = previous ? schemaVersion(git("show", "refs/tags/" + previous + ":" + schema)) : 0;
  const working = schemaVersion(readFileSync(join(root, schema), "utf8"));
  const db = process.platform === "win32" && process.env.APPDATA && !process.env.CI
    ? join(process.env.APPDATA, "com.opsentr.yunwei", "app.db") : null;
  const local = db && statSync(db, { throwIfNoEntry: false }) ? localVersion(db) : null;
  assertCompatible(candidate, baseline, working, local);
  if (git("diff", "--name-only", target, "--", "src-tauri/src/database", "src-tauri/src/models/approval_ticket.rs")
    || git("ls-files", "--others", "--exclude-standard", "--", "src-tauri/src/database")) {
    throw new Error("存在未纳入发布提交的数据库改动，请核对迁移及关联文件。");
  }
  console.log({ ref, version, previous, baseline, candidate, working, local });
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try { main(); } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
