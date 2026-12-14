"""CI 失败时把日志里最有用的一段写成 ::error 注解(Actions 日志接口在本仓库的协作环境里读不到)。

- 去掉超长行(tauri 失败时会打出一行几 KB 的环境变量嵌套),免得把真正的报错挤出去
- 优先从第一处报错(gradle 的 "What went wrong"、rustc 的 error、异常)往后截,找不到再取末尾
"""
import re
import sys

LIMIT = 3500
lines = []
for raw in open(sys.argv[1], encoding="utf-8", errors="replace").read().replace("\r", "").split("\n"):
    lines.append(raw if len(raw) <= 600 else raw[:200] + f" …[省略 {len(raw) - 200} 字符]")

pat = re.compile(r"What went wrong|^error(\[|:)|\berror:|FAILURE:|Exception|panicked|npm ERR|ERR_")
start = next((i for i, l in enumerate(lines) if pat.search(l)), None)
if start is None:
    text = "\n".join(lines)[-LIMIT:]
else:
    text = "\n".join(lines[max(0, start - 3):])[:LIMIT]
print("::error title=失败日志::" + text.replace("%", "%25").replace("\n", "%0A"))
