/**
 * 输出高亮规则用例：node --experimental-strip-types src/lib/highlight.test.ts
 */
import { highlightLine, type HighlightKind } from "./highlight.ts";

let failed = 0;
function expect(line: string, want: Array<[string, HighlightKind]>, why: string) {
  const got = highlightLine(line).map((s) => [line.slice(s.start, s.end), s.kind]);
  if (JSON.stringify(got) !== JSON.stringify(want)) {
    failed++;
    console.error(`  ✗ ${why}\n    ${JSON.stringify(line)}\n    得到 ${JSON.stringify(got)}\n    应为 ${JSON.stringify(want)}`);
  }
}

expect("root@mail:~# fail2ban-client status postfix-relay",
  [["root@mail", "promptUser"], [":~", "promptPath"], ["#", "promptMark"]], "root 提示符,命令本身不着色");
expect("ubuntu@web-1:/etc/nginx$ ls -la 10",
  [["ubuntu@web-1", "promptUser"], [":/etc/nginx", "promptPath"], ["$", "promptMark"]], "普通用户提示符");
expect("(venv) dev@box:~/app$ ",
  [["dev@box", "promptUser"], [":~/app", "promptPath"], ["$", "promptMark"]], "带 venv 前缀");
expect("|  |- Currently failed: 0",
  [["|  |-", "tree"], ["Currently failed:", "label"], ["0", "number"]], "树形 + 标签 + 数字");
expect("   `- Banned IP list:   102.220.161.218 139.28.241.93",
  [["`-", "tree"], ["Banned IP list:", "label"], ["102.220.161.218", "ip"], ["139.28.241.93", "ip"]], "IP 列表");
expect("|- Filter", [["|-", "tree"]], "只有树形连线");
expect("Status for the jail: postfix-relay", [["Status for the jail:", "label"]], "标签");
expect("listen 10.0.0.0/8 and 1.2.3.4:8080", [["10.0.0.0/8", "ip"], ["1.2.3.4:8080", "ip"]], "CIDR 与端口");
expect("nginx version 1.24.0 at 12:30:01", [], "版本号和时间不当数字");
expect("", [], "空行");

if (failed) { console.error(`${failed} 个用例失败`); process.exit(1); }
console.log("highlight: 全部通过");
