import { existsSync, readFileSync } from "node:fs";
import { versions } from "./release-config.mjs";
const { version, identifier } = versions();
const tag = process.argv[2];
if (tag && tag !== `v${version}`) throw Error(`发布标签必须为 v${version}`);
if (tag) {
  const notesPath = `docs/releases/v${version}.md`;
  if (!existsSync(notesPath) || !readFileSync(notesPath, "utf8").trim()) {
    throw Error(`缺少或空的发布说明文件：${notesPath}`);
  }
}
console.log(`版本 ${version} · 标识 ${identifier} · 发布者 kasen`);
