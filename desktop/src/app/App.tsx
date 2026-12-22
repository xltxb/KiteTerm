import { useEffect, useRef, useState } from "react";
import { BridgePairDialog } from "@/components/BridgePairDialog";
import { BridgeScreenDialog } from "@/components/BridgeScreenDialog";
import { BridgeApprovalDialog } from "@/components/BridgeApprovalDialog";
import { NodeWardenUnlockDialog } from "@/components/NodeWardenUnlockDialog";
import { NodeWardenLockedBanner } from "@/components/NodeWardenLockedBanner";
import { useNodeWardenStore } from "@/stores/nodewarden";
import { nodewardenErrorKind } from "@/lib/nodewarden";
import { ipc } from "@/ipc";
import { reconnectTargets, shouldMask } from "@/lib/lifecycle";
import { Sidebar } from "./Sidebar";
import { CommandPalette } from "./CommandPalette";
import { TerminalScreen } from "@/screens/TerminalScreen";
import { HostsScreen } from "@/screens/HostsScreen";
import { TransferScreen } from "@/screens/TransferScreen";
import { ForwardsScreen } from "@/screens/ForwardsScreen";
import { CertsScreen } from "@/screens/CertsScreen";
import { MonitorScreen } from "@/screens/MonitorScreen";
import { KeysScreen } from "@/screens/KeysScreen";
import { SnippetsScreen } from "@/screens/SnippetsScreen";
import { SyncScreen } from "@/screens/SyncScreen";
import { TeamsScreen } from "@/screens/TeamsScreen";
import { SettingsScreen } from "@/screens/SettingsScreen";
import { useDataStore } from "@/stores/data";
import { useFeaturesStore } from "@/stores/features";
import { useSessionStore } from "@/stores/session";
import { useSyncStore } from "@/stores/sync";
import { useUiStore } from "@/stores/ui";
import { useTeamsStore } from "@/stores/teams";
import { confirmAction } from "@/lib/dialog";
import { mobileScreen } from "@/lib/mobileNav";
import { BottomTabs } from "@/mobile/BottomTabs";
import { MeSwitch } from "@/mobile/MeSwitch";

export function App() {
  const { screen: rawScreen, setPalette, loadSettings, go } = useUiStore();
  const compact = useUiStore((s) => s.widthTier === "compact");
  // 手机宽度下隐藏的屏(传输、转发、证书、密钥)回落到主机 (#108)
  const screen = compact ? mobileScreen(rawScreen) : rawScreen;
  const load = useDataStore((s) => s.load);
  const loadSync = useSyncStore((s) => s.load);
  const loadFeatures = useFeaturesStore((s) => s.load);

  const restored = useRef(false);
  const teamVault = useFeaturesStore((s) => s.features.teamVault);
  const lastSync = useSyncStore((s) => s.status.lastSyncAt);

  // 团队列表随同步刷新(同步时后端会新增 / 清理团队),列表的空间筛选与徽标用得到
  useEffect(() => {
    if (!teamVault) return;
    void useTeamsStore.getState().load();
  }, [teamVault, lastSync]);

  useEffect(() => {
    void loadSettings();
    void load();
    // 读完同步状态再自动拉一次:启动即把别的设备上的改动带过来
    void loadSync().then(() => useSyncStore.getState().autoSync());
    void loadFeatures();
    // NodeWarden:订阅上锁/解锁/等待事件(wire 内含首次 refresh,重复调用无副作用)
    useNodeWardenStore.getState().wire();
    void useNodeWardenStore.getState().refresh();

    // 启动恢复会话(设置关闭时后端返回空列表)
    if (!restored.current) {
      restored.current = true;
      void (async () => {
        const targets = await ipc.restoreTargets();
        // 因 NodeWarden 上锁 / 未登录而失败的会话:解锁一次后全部重开
        const vaultFailed: string[] = [];
        let needLogin = false;
        for (const hostId of targets) {
          try {
            await useSessionStore.getState().open(hostId);
          } catch (err) {
            const kind = nodewardenErrorKind(String(err));
            if (kind === "locked" || kind === "notConfigured") {
              vaultFailed.push(hostId);
              if (kind === "notConfigured") needLogin = true;
            }
            // 其余(需要密码或主机不可达)跳过,由用户手动重连
          }
        }
        if (vaultFailed.length) {
          useNodeWardenStore.getState().openUnlock(() => {
            void (async () => {
              for (const hostId of vaultFailed) {
                try {
                  await useSessionStore.getState().open(hostId);
                } catch {
                  /* 解锁后仍失败的跳过 */
                }
              }
            })();
          }, { login: needLogin });
        }
      })();
    }

    // 退出前确认(后端拦截 CloseRequested 后询问)
    return ipc.onCloseRequested((n) => {
      void confirmAction(`还有 ${n} 个会话打开中,确认退出 KiteTerm?`, "退出确认").then((ok) => {
        if (ok) void ipc.appQuit();
      });
    });
  }, [loadSettings, load, loadSync, loadFeatures]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      if (mod && (e.key === "k" || e.key === "K")) {
        e.preventDefault();
        setPalette(!useUiStore.getState().paletteOpen);
      } else if (e.key === "Escape" && useUiStore.getState().paletteOpen) {
        setPalette(false);
      } else if (mod && (e.key === "u" || e.key === "U")) {
        e.preventDefault();
        go("transfer");
      } else if (mod && e.key >= "1" && e.key <= "9") {
        const { sessions, setActive } = useSessionStore.getState();
        const idx = Number(e.key) - 1;
        if (sessions[idx]) {
          e.preventDefault();
          setActive(sessions[idx].id);
          go("terminal");
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [setPalette, go]);

  // 窗口宽度跨档时自动折叠侧栏 / 收起右栏(档内不动,尊重手动操作)。
  // rAF 合并同一帧内的多次 resize —— 拖动窗口时 resize 触发很密。
  const applyWidth = useUiStore((s) => s.applyWidth);
  useEffect(() => {
    let raf = 0;
    const onResize = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => applyWidth(window.innerWidth));
    };
    onResize(); // 启动时按当前尺寸定一次
    window.addEventListener("resize", onResize);
    return () => {
      cancelAnimationFrame(raf);
      window.removeEventListener("resize", onResize);
    };
  }, [applyWidth]);

  // 手机上软键盘弹出时 visual viewport 变矮、layout viewport 不变:按可见高度定外壳高度,
  // 终端随之 fit,不被键盘盖住 (#109)
  useEffect(() => {
    const vv = window.visualViewport;
    if (!compact || !vv) return;
    const apply = () => document.documentElement.style.setProperty("--app-h", `${Math.round(vv.height)}px`);
    apply();
    vv.addEventListener("resize", apply);
    return () => {
      vv.removeEventListener("resize", apply);
      document.documentElement.style.removeProperty("--app-h");
    };
  }, [compact]);

  // 回前台 / 网络恢复:正在退避等待的会话立即重连,不等退避 (#110)。
  // 已连接的会话不动 —— 连接可能还活着,强行重连会杀掉远端正在跑的程序。
  useEffect(() => {
    const kick = () => {
      if (document.visibilityState !== "visible") return;
      for (const id of reconnectTargets(useSessionStore.getState().sessions)) {
        void ipc.reconnectNow(id).catch(() => {});
      }
    };
    document.addEventListener("visibilitychange", kick);
    window.addEventListener("online", kick);
    window.addEventListener("focus", kick);
    return () => {
      document.removeEventListener("visibilitychange", kick);
      window.removeEventListener("online", kick);
      window.removeEventListener("focus", kick);
    };
  }, []);

  // 手机切后台 / 进多任务切换器时盖上遮罩,免得系统后台快照里留下终端内容 (#110)
  const [masked, setMasked] = useState(false);
  useEffect(() => {
    if (!compact) { setMasked(false); return; }
    // 焦点按事件记,不用 document.hasFocus():部分 WebView 在失焦事件里仍报告有焦点
    let focused = true;
    const update = (e: Event) => {
      if (e.type === "blur" || e.type === "pagehide") focused = false;
      if (e.type === "focus" || e.type === "pageshow") focused = true;
      setMasked(shouldMask(true, document.visibilityState, focused));
    };
    const evs: [EventTarget, string][] = [[document, "visibilitychange"], [window, "blur"], [window, "focus"], [window, "pagehide"], [window, "pageshow"]];
    for (const [t, e] of evs) t.addEventListener(e, update);
    return () => { for (const [t, e] of evs) t.removeEventListener(e, update); };
  }, [compact]);

  // 外部工具的 list_sessions 要标出「用户当前看着的标签」
  const activeSessionId = useSessionStore((s) => s.activeId);
  useEffect(() => {
    void ipc.bridgeSetActiveSession(activeSessionId).catch(() => {});
  }, [activeSessionId]);

  return (
    <div className="app-shell" data-compact={compact ? "true" : "false"}>
      {masked && <div className="privacy-mask" aria-hidden="true">KiteTerm</div>}
      {!compact && <Sidebar />}
      <main className="app-main">
        <NodeWardenLockedBanner />
        {/* 终端界面始终挂载,避免切屏丢失 xterm DOM;其余界面按需渲染 */}
        <div className="screen-slot" data-visible={screen === "terminal" ? "true" : "false"}>
          <TerminalScreen />
        </div>
        {compact && (screen === "sync" || screen === "settings" || screen === "teams") && <MeSwitch />}
        {screen === "hosts" && <HostsScreen />}
        {screen === "transfer" && <TransferScreen />}
        {screen === "forwards" && <ForwardsScreen />}
        {screen === "certs" && <CertsScreen />}
        {screen === "monitor" && <MonitorScreen />}
        {screen === "keys" && <KeysScreen />}
        {screen === "snippets" && <SnippetsScreen />}
        {screen === "sync" && <SyncScreen />}
        {screen === "teams" && <TeamsScreen />}
        {screen === "settings" && <SettingsScreen />}
      </main>
      {compact && <BottomTabs />}
      <CommandPalette />
      <BridgePairDialog />
      <BridgeScreenDialog />
      <BridgeApprovalDialog />
      <NodeWardenUnlockDialog />
    </div>
  );
}
