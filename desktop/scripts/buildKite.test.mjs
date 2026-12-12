/** 打包前构建 kite sidecar (#85):按 Tauri 给的目标三元组决定怎么编、产物放哪。 */
import { plan } from "./buildKite.mjs";

let failed = 0;
const eq = (a, b, msg) => {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    failed++;
    console.error(`FAIL: ${msg}: ${JSON.stringify(a)} != ${JSON.stringify(b)}`);
  }
};
const HOST = "x86_64-unknown-linux-gnu";

// 与宿主相同:不加 --target,产物在 target/release
eq(plan({ triple: HOST, host: HOST, debug: false }), {
  builds: [{ args: ["build", "--release", "-p", "kite-cli", "--bin", "kite"], out: "target/release/kite" }],
  lipo: false,
  dest: `binaries/kite-${HOST}`,
}, "宿主目标");

// 交叉目标:加 --target,产物在 target/<三元组>/release
eq(plan({ triple: "aarch64-apple-darwin", host: "x86_64-apple-darwin", debug: false }).builds,
  [{ args: ["build", "--release", "-p", "kite-cli", "--bin", "kite", "--target", "aarch64-apple-darwin"], out: "target/aarch64-apple-darwin/release/kite" }],
  "交叉编译");

// Windows:产物与目标文件都带 .exe
{
  const p = plan({ triple: "x86_64-pc-windows-msvc", host: "x86_64-pc-windows-msvc", debug: false });
  eq(p.builds[0].out, "target/release/kite.exe", "Windows 产物");
  eq(p.dest, "binaries/kite-x86_64-pc-windows-msvc.exe", "Windows sidecar 文件名");
}

// macOS 通用包:两个架构各编一次再 lipo 合并
{
  const p = plan({ triple: "universal-apple-darwin", host: "aarch64-apple-darwin", debug: false });
  eq(p.builds.map((b) => b.out), ["target/aarch64-apple-darwin/release/kite", "target/x86_64-apple-darwin/release/kite"], "通用包两个架构");
  eq(p.builds.every((b) => b.args.includes("--target")), true, "通用包都显式指定架构");
  eq(p.lipo, true, "需要 lipo");
  eq(p.dest, "binaries/kite-universal-apple-darwin", "通用包文件名");
}

// tauri build --debug:用 debug 产物
eq(plan({ triple: HOST, host: HOST, debug: true }).builds[0], { args: ["build", "-p", "kite-cli", "--bin", "kite"], out: "target/debug/kite" }, "调试构建");

// 没给目标(直接手动运行):按宿主
eq(plan({ triple: undefined, host: HOST, debug: false }).dest, `binaries/kite-${HOST}`, "缺省用宿主");

if (failed) {
  console.error(`buildKite: ${failed} 项失败`);
  process.exit(1);
}
console.log("buildKite: 全部通过");
