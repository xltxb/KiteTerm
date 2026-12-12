/** 远程吊销设备的前端逻辑 (#112)。平台接口约定见 desktop/src-tauri/src/devices.rs */

export interface PlatformDevice {
  deviceId: string;
  name: string;
  kind: string;
  lastSeenAt: string | null;
  current: boolean;
}

export type DeviceErrorKind = "revoked" | "unsupported" | "login" | "other";

/** 后端错误以错误码开头(`CODE: 说明`),只认开头,正文里提到不算 */
export function deviceErrorKind(e: unknown): DeviceErrorKind {
  const s = e instanceof Error ? e.message : String(e);
  if (s.startsWith("DEVICE_REVOKED")) return "revoked";
  if (s.startsWith("UNSUPPORTED")) return "unsupported";
  if (s.startsWith("LOGIN_REQUIRED")) return "login";
  return "other";
}

/** 本机最前,其余按最近在线倒序,从没在线过的排最后;不改原数组 */
export function sortDevices(list: PlatformDevice[]): PlatformDevice[] {
  return [...list].sort((a, b) => {
    if (a.current !== b.current) return a.current ? -1 : 1;
    if (a.lastSeenAt === b.lastSeenAt) return 0;
    if (a.lastSeenAt === null) return 1;
    if (b.lastSeenAt === null) return -1;
    return a.lastSeenAt < b.lastSeenAt ? 1 : -1;
  });
}

export function revokePrompt(d: PlatformDevice): string {
  return (
    `吊销「${d.name}」后,它的登录令牌立即作废,下次联网时会清空本地保存的主机、密钥和片段。\n\n` +
    "做不到的:它一直离线就清不掉;已经被拷走的数据也收不回。" +
    "如果设备上有重要密钥,建议同时在服务器上换掉对应的公钥。"
  );
}
