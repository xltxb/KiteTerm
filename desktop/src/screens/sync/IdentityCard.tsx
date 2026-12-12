import { useEffect, useState } from "react";
import { Fingerprint } from "lucide-react";
import { ipc } from "@/ipc";
import { useFeature } from "@/stores/features";
import { useSyncStore } from "@/stores/sync";
import type { IdentityInfo } from "@/types";

/** 身份密钥卡(团队空间的前提):显示本人安全码,供成员间当面或电话核对 */
export function IdentityCard() {
  const on = useFeature("teamVault");
  const lastSync = useSyncStore((s) => s.status.lastSyncAt);
  const [info, setInfo] = useState<IdentityInfo | null>(null);

  useEffect(() => {
    if (!on) return;
    ipc.identityInfo().then(setInfo).catch(() => setInfo(null));
  }, [on, lastSync]);

  if (!on || !info) return null;
  return (
    <div className="card row gap-12 pad-card mt-12">
      <Fingerprint size={15} />
      <div className="grow lh-normal">
        <div className="fs-sm t-strong w-semi">身份密钥安全码</div>
        <div className="mono fs-sm mt-4" style={{ wordSpacing: "0.4em" }}>{info.safetyCode}</div>
        <div className="fs-xs t-faint mt-4">
          加入团队时可与管理员核对这串数字。身份密钥由主密钥保护,更换主密码前请先记下恢复短语。
        </div>
      </div>
    </div>
  );
}
