/** 手机宽度下取代侧栏的底部 Tab 栏 (#108)。 */
import type { ReactNode } from "react";
import { CircleUser } from "lucide-react";
import { KtHosts, KtMonitor, KtSnippets, KtTerminal } from "@/components/icons";
import { MOBILE_TABS, tabOf, type MobileTab } from "@/lib/mobileNav";
import { useUiStore } from "@/stores/ui";

const ICON: Record<MobileTab, ReactNode> = {
  hosts: <KtHosts size={20} />,
  terminal: <KtTerminal size={20} />,
  monitor: <KtMonitor size={20} />,
  snippets: <KtSnippets size={20} />,
  me: <CircleUser size={20} strokeWidth={1.6} />,
};

export function BottomTabs() {
  const { screen, go } = useUiStore();
  const active = tabOf(screen);
  return (
    <nav className="bottom-tabs" aria-label="主导航">
      {MOBILE_TABS.map((t) => (
        <button
          key={t.tab}
          type="button"
          className="bottom-tab"
          data-active={active === t.tab ? "true" : "false"}
          aria-current={active === t.tab ? "page" : undefined}
          onClick={() => go(t.screen)}
        >
          {ICON[t.tab]}
          <span>{t.label}</span>
        </button>
      ))}
    </nav>
  );
}
