/** 团队空间:列表筛选、徽标、只读判定、移动归属 (#102)。 */
import {
  PERSONAL, spaceOptions, filterBySpace, spaceBadge, readonlyReason, moveTargets, moveWarning, groupBySpace,
  type TeamRow,
} from "./spaces.ts";

let failed = 0;
function check(cond: boolean, msg: string) {
  if (!cond) { console.error("FAIL: " + msg); failed++; }
}

const team = (tid: string, name: string, role: TeamRow["role"], status: TeamRow["status"] = "active"): TeamRow =>
  ({ tid, name, role, ver: 1, status, exportPolicy: "allow" });
const teams = [team("t2", "运维组", "member"), team("t1", "安全", "readonly"), team("t3", "旧团队", "admin", "removed"),
               team("t4", "新加入", "member", "pending_key")];

// ---- 筛选项
const opts = spaceOptions(teams);
check(opts.map((o) => o.value).join() === "all,personal,team:t1,team:t4,team:t2", "全部 / 个人 / 各团队按名称(拼音)排序;已移出的团队不出现");
check(opts[0].label === "全部" && opts[1].label === "个人", "前两项是全部与个人");
check(opts.find((o) => o.value === "team:t4")!.label.includes("等待"), "未激活团队标出等待确认");

// ---- 筛选
const items = [{ id: "a", space: "personal" }, { id: "b", space: "team:t1" }, { id: "c" }, { id: "d", space: "team:t2" }];
check(filterBySpace(items, "all").length === 4, "全部不过滤");
check(filterBySpace(items, PERSONAL).map((x) => x.id).join() === "a,c", "缺 space 字段的(旧后端)当作个人");
check(filterBySpace(items, "team:t1").map((x) => x.id).join() === "b", "按团队过滤");
check(filterBySpace(items, "team:gone").length === 0, "不存在的团队为空");

// ---- 徽标
check(spaceBadge("personal", teams) === null, "个人不显示徽标");
check(spaceBadge(undefined, teams) === null, "缺 space 不显示徽标");
check(spaceBadge("team:t2", teams) === "运维", "团队名取前两个字");
check(spaceBadge("team:zz", teams) === "团队", "本机不认识的团队显示「团队」");
const en = [team("t9", "ops team", "member")];
check(spaceBadge("team:t9", en) === "OP", "英文名取前两个字母并大写");

// ---- 只读
check(readonlyReason("personal", teams) === null, "个人空间可写");
check(readonlyReason("team:t2", teams) === null, "成员可写");
check(readonlyReason("team:t1", teams) === "只读成员", "只读成员");
check(readonlyReason("team:t4", teams) === "等待管理员确认", "未激活团队不可写");
check(readonlyReason("team:t3", teams) === "已不在该团队", "已移出的团队不可写");
check(readonlyReason("team:zz", teams) === "已不在该团队", "不认识的团队不可写");

// ---- 移动归属
check(moveTargets("personal", teams).map((o) => o.value).join() === "team:t2", "个人只能移到可写的团队");
check(moveTargets("team:t2", teams).map((o) => o.value).join() === "personal", "团队可移回个人");
check(moveTargets("team:t1", teams).length === 0, "只读空间不能移出");
check(moveTargets("team:t4", teams).length === 0, "未激活团队不能移出");

const toTeam = moveWarning("personal", "team:t2", teams, { entity: "host", withKey: true });
check(toTeam.includes("运维组") && toTeam.includes("私钥") && toTeam.includes("无法收回"), "个人→团队写明谁能看到、含私钥、无法收回: " + toTeam);
check(!moveWarning("personal", "team:t2", teams, { entity: "snippet" }).includes("私钥"), "片段不提私钥");
const toMine = moveWarning("team:t2", "personal", teams, { entity: "host" });
check(toMine.includes("其他成员") && toMine.includes("副本"), "团队→个人写明其他成员仍有副本: " + toMine);

// ---- 分节
const sections = groupBySpace(items, teams);
check(sections.map((s) => s.label).join() === "个人,安全,运维组", "个人在前,团队按名称;空的空间不出节");
check(sections[0].items.map((x) => x.id).join() === "a,c", "节内保持原顺序");
check(groupBySpace([{ id: "x" }], teams).length === 1, "全是个人时只有一节");
check(moveWarning("personal", "team:t2", teams, { entity: "key" }).includes("含私钥"), "移动密钥提示含私钥");
const orphan = groupBySpace([{ id: "o", space: "team:gone" }], teams);
check(orphan.length === 1 && orphan[0].label === "团队" && orphan[0].items[0].id === "o", "本机不认识的团队空间也单独成节,不丢条目");

if (failed) {
  console.error(`spaces: ${failed} 项失败`);
  process.exit(1);
}
console.log("spaces: 全部通过");
