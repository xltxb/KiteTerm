// NodeWarden 后端错误串分类:后端以固定前缀标记错误,前端据此决定弹解锁/登录/二步验证
// 前缀的唯一来源:src-tauri/src/nodewarden/errors.rs;前端只在此处识别,勿在别处另写匹配
export type NodeWardenErrorKind = "locked" | "notConfigured" | "twoFactor";

export function nodewardenErrorKind(msg: string): NodeWardenErrorKind | null {
  if (msg.includes("NODEWARDEN_LOCKED")) return "locked";
  if (msg.includes("NODEWARDEN_NOT_CONFIGURED")) return "notConfigured";
  if (msg.includes("TWO_FACTOR_REQUIRED")) return "twoFactor";
  return null;
}

/** 解锁/登录对话框状态;callbacks 在成功后依次执行(用于继续被打断的连接),取消则全部丢弃 */
export type NodeWardenDialogState = { mode: "unlock" | "login"; callbacks: Array<() => void> };

/** 打开(或并入已打开的)对话框:回调排队不丢;任一请求要求登录则用登录模式 */
export function mergeDialog(
  prev: NodeWardenDialogState | null,
  mode: "unlock" | "login",
  onDone?: () => void,
): NodeWardenDialogState {
  return {
    mode: prev?.mode === "login" || mode === "login" ? "login" : "unlock",
    callbacks: [...(prev?.callbacks ?? []), ...(onDone ? [onDone] : [])],
  };
}

export function runDialogCallbacks(d: NodeWardenDialogState | null) {
  for (const cb of d?.callbacks ?? []) cb();
}
