#!/usr/bin/env node
// Cursor 集成的发布 / 回滚脚本（P4）。
// 用法:
//   node scripts/cursor-release.mjs check
//   node scripts/cursor-release.mjs build
//   node scripts/cursor-release.mjs tag <version>
//   node scripts/cursor-release.mjs rollback <tag>
// 说明：只调用仓库自身构建与 git，不捆绑 CR BYOK 二进制、代码或资源。
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = process.cwd();
const run = (cmd, args) => {
  console.log(`$ ${cmd} ${args.join(" ")}`);
  execFileSync(cmd, args, { cwd: root, stdio: "inherit", shell: process.platform === "win32" });
};
const status = () => execFileSync("git", ["status", "--porcelain"], { cwd: root, encoding: "utf8" }).trim();

const cmd = process.argv[2] || "check";
if (cmd === "check") {
  // 发布前门禁：无未提交改动、关键文件存在、不含 CR BYOK 产物
  const dirty = status();
  if (dirty) {
    console.error("工作区有未提交改动，拒绝发布检查:\n" + dirty);
    process.exit(1);
  }
  const required = [
    "src-tauri/src/cursor_gateway/mod.rs",
    "src-tauri/src/cursor_gateway/account.rs",
    "src-tauri/src/cursor_gateway/runtime.rs",
    "src-tauri/src/cursor_gateway/policy.rs",
    "src-tauri/src/cursor_gateway/compat.rs",
    "docs/cursor-integration-plan-zh.md",
    "docs/cursor-account-state-injection-zh.md",
  ];
  const missing = required.filter((f) => !existsSync(join(root, f)));
  if (missing.length) {
    console.error("缺少关键文件: " + missing.join(", "));
    process.exit(1);
  }
  const crbyokBundled = execFileSync("git", ["ls-files"], { cwd: root, encoding: "utf8" })
    .split("\n")
    .filter((f) => /crbyok/i.test(f) && /\.(go|exe|dll|so|dylib|bin)$/i.test(f));
  if (crbyokBundled.length) {
    console.error("检测到可能捆绑的 CR BYOK 产物: " + crbyokBundled.join(", "));
    process.exit(1);
  }
  console.log("release check ok: 关键文件齐全、工作区干净、无 CR BYOK 捆绑产物");
} else if (cmd === "build") {
  run("pnpm", ["typecheck"]);
  run("cargo", ["test", "--manifest-path", "src-tauri/Cargo.toml", "--lib", "cursor_gateway", "--", "--test-threads=8"]);
  const outDir = join(root, "release-artifacts");
  if (!existsSync(outDir)) mkdirSync(outDir, { recursive: true });
  const manifest = {
    product: "cc-switch-cursor",
    builtAt: new Date().toISOString(),
    commit: execFileSync("git", ["rev-parse", "HEAD"], { cwd: root, encoding: "utf8" }).trim(),
    platforms: {
      windows: "primary_verification_target",
      macos: "default_compatible_pending_user_feedback",
      linux: "default_compatible_pending_user_feedback",
    },
    accountSimulation: "default_off_local_simulation",
    bundlesCrbyok: false,
  };
  writeFileSync(join(outDir, "cursor-release-manifest.json"), JSON.stringify(manifest, null, 2));
  console.log("build ok, manifest: release-artifacts/cursor-release-manifest.json");
} else if (cmd === "tag") {
  const version = process.argv[3];
  if (!version) throw new Error("usage: tag <version>");
  run("git", ["tag", "-a", `cursor-v${version}`, "-m", `Cursor integration v${version}`]);
  console.log(`tagged cursor-v${version}`);
} else if (cmd === "rollback") {
  const tag = process.argv[3];
  if (!tag) throw new Error("usage: rollback <tag>");
  // 回滚采用显式 revert 提示：不自动丢弃用户未提交改动（含 Cursor 原型）。
  if (status()) {
    console.error("工作区有未提交改动，拒绝自动回滚以免丢失用户修改。请先 git stash 或提交。");
    process.exit(1);
  }
  console.log(`回滚到 ${tag} 的推荐方式（需人工确认）: git revert --no-edit ${tag}..HEAD`);
  console.log("外部设置由 settings-journal.json 与账号状态 journal 在启动/关闭接管时自动还原。");
} else {
  console.error("unknown command: " + cmd);
  process.exit(2);
}