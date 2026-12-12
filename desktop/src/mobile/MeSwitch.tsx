/** 「我的」Tab 下的二级切换:同步 / 团队 / 设置 (#108)。 */
import { Segmented } from "@/components/ui";
import { useFeaturesStore } from "@/stores/features";
import { useUiStore } from "@/stores/ui";
import type { Screen } from "@/types";

export function MeSwitch() {
  const { screen, go } = useUiStore();
  const f = useFeaturesStore((s) => s.features);
  const items: { value: Screen; label: string }[] = [
    { value: "sync", label: "同步" },
    ...(f.sync && f.teamVault ? [{ value: "teams" as Screen, label: "团队" }] : []),
    { value: "settings", label: "设置" },
  ];
  return (
    <div className="me-switch">
      <Segmented value={screen} options={items} onChange={(v) => go(v as Screen)} />
    </div>
  );
}
