#!/usr/bin/env node
/** 打包前构建 kite 命令行,放到 src-tauri/binaries/kite-<目标三元组>[.exe],供 Tauri sidecar(externalBin)打进安装包 (#85)。
 *
 *  由 `pnpm tauri:build` 经 tauri.sidecar.conf.json 的 beforeBuildCommand 调用;Tauri 会设置
 *  TAURI_ENV_TARGET_TRIPLE 与 TAURI_ENV_DEBUG。也可以手动运行(按宿主目标构建)。
 *  sidecar 不放进 tauri.conf.json:tauri-build 在编译期要求该文件存在,放进去会让 `cargo test` 在干净的检出里失败。 */
import { execFileSync } from "node:child_process";
import { copyFileSync, chmodSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/** 构建计划(纯函数,便于测试);路径相对 src-tauri */
export function plan({ triple, host, debug }) {
  const target = triple || host;
  const exe = target.includes("windows") ? ".exe" : "";
  const profile = debug ? "debug" : "release";
  const build = (t) => {
    const args = ["build", ...(debug ? [] : ["--release"]), "-p", "kite-cli", "--bin", "kite"];
    if (t === host && target !== "universal-apple-darwin") return { args, out: `target/${profile}/kite${exe}` };
    return { args: [...args, "--target", t], out: `target/${t}/${profile}/kite${exe}` };
  };
  const universal = target === "universal-apple-darwin";
  return {
    builds: universal ? ["aarch64-apple-darwin", "x86_64-apple-darwin"].map(build) : [build(target)],
    lipo: universal,
    dest: `binaries/kite-${target}${exe}`,
  };
}

function hostTriple() {
  const out = execFileSync("rustc", ["-vV"]).toString();
  const m = /^host: (.+)$/m.exec(out);
  if (!m) throw new Error("无法从 rustc -vV 取得宿主三元组");
  return m[1].trim();
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..", "src-tauri");
  const p = plan({
    triple: process.env.TAURI_ENV_TARGET_TRIPLE,
    host: hostTriple(),
    debug: process.env.TAURI_ENV_DEBUG === "true",
  });
  for (const b of p.builds) {
    console.log(`[kite] cargo ${b.args.join(" ")}`);
    execFileSync("cargo", b.args, { cwd: root, stdio: "inherit" });
  }
  const dest = join(root, p.dest);
  mkdirSync(dirname(dest), { recursive: true });
  if (p.lipo) {
    execFileSync("lipo", ["-create", "-output", dest, ...p.builds.map((b) => join(root, b.out))], { stdio: "inherit" });
  } else {
    copyFileSync(join(root, p.builds[0].out), dest);
  }
  chmodSync(dest, 0o755);
  console.log(`[kite] sidecar 就绪:${p.dest}`);
}
