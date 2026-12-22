// NodeWarden 后端错误串分类:后端以固定前缀标记错误,前端据此决定弹解锁/登录/二步验证
export type NodeWardenErrorKind = "locked" | "notConfigured" | "twoFactor";

export function nodewardenErrorKind(msg: string): NodeWardenErrorKind | null {
  if (msg.includes("NODEWARDEN_LOCKED")) return "locked";
  if (msg.includes("NODEWARDEN_NOT_CONFIGURED")) return "notConfigured";
  if (msg.includes("TWO_FACTOR_REQUIRED")) return "twoFactor";
  return null;
}
