import { useEffect, useState } from "react";
import { KeyRound } from "lucide-react";
import { Button, TextInput } from "@/components/ui";
import { ipc } from "@/ipc";
import { nodewardenErrorKind, runDialogCallbacks } from "@/lib/nodewarden";
import { useNodeWardenStore } from "@/stores/nodewarden";

/** NodeWarden 解锁 / 登录弹框:unlock 只要主密码;login 要服务器、邮箱、主密码,需要时追加两步验证码 */
export function NodeWardenUnlockDialog() {
  const dialog = useNodeWardenStore((s) => s.dialog);
  const status = useNodeWardenStore((s) => s.status);
  const closeDialog = useNodeWardenStore((s) => s.closeDialog);
  const [serverUrl, setServerUrl] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [totp, setTotp] = useState("");
  const [needTotp, setNeedTotp] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // 打开时带入已知服务器/邮箱;关闭时清空所有输入(密码、验证码不留在内存里)
  useEffect(() => {
    if (dialog) {
      setServerUrl(status.serverUrl ?? "");
      setEmail(status.email ?? "");
    } else {
      setServerUrl("");
      setEmail("");
      setPassword("");
      setTotp("");
      setNeedTotp(false);
      setError(null);
      setBusy(false);
    }
    // 只在弹框开关时初始化
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [dialog]);

  if (!dialog) return null;
  const login = dialog.mode === "login";
  const valid = login
    ? serverUrl.trim() && email.trim() && password && (!needTotp || totp.trim())
    : !!password;

  const submit = async () => {
    if (!valid || busy) return;
    setBusy(true);
    setError(null);
    try {
      if (login) {
        await ipc.nodewardenLogin(serverUrl.trim(), email.trim(), password, needTotp ? totp.trim() : undefined);
      } else {
        await ipc.nodewardenUnlock(password);
      }
      await useNodeWardenStore.getState().refresh();
      const done = dialog;
      closeDialog();
      runDialogCallbacks(done);
    } catch (err) {
      const msg = String(err);
      if (login && nodewardenErrorKind(msg) === "twoFactor" && !needTotp) {
        setNeedTotp(true); // 原地追加验证码输入,用户填好后重试
      } else {
        setError(msg);
      }
    } finally {
      setBusy(false);
    }
  };

  const onKey = (e: React.KeyboardEvent) => { if (e.key === "Enter") void submit(); };

  return (
    <div className="modal-overlay" onClick={closeDialog}>
      <div className="modal sm" onClick={(e) => e.stopPropagation()}>
        <h3 className="modal-title tight row gap-8">
          <KeyRound size={15} />{login ? "登录 NodeWarden" : "解锁 NodeWarden"}
        </h3>
        <div className="fs-sm t-muted mb-16">
          {login ? "登录后可在主机里绑定保险库中的账号密码或 SSH 私钥。" : `${status.email ?? ""} 已上锁,请输入主密码。`}
        </div>
        <div className="col gap-10">
          {login && (
            <>
              <TextInput label="服务器地址" placeholder="https://vault.example.com" value={serverUrl} onChange={(e) => setServerUrl(e.target.value)} onKeyDown={onKey} />
              <TextInput label="邮箱" placeholder="me@example.com" value={email} onChange={(e) => setEmail(e.target.value)} onKeyDown={onKey} />
            </>
          )}
          <TextInput label="主密码" type="password" autoFocus={!login} value={password} onChange={(e) => setPassword(e.target.value)} onKeyDown={onKey} />
          {login && needTotp && (
            <TextInput label="两步验证码" autoFocus inputMode="numeric" value={totp} onChange={(e) => setTotp(e.target.value)} onKeyDown={onKey} />
          )}
        </div>
        {error && <div className="fs-sm t-danger mt-12 lh-normal">{error}</div>}
        <div className="modal-actions">
          <Button variant="ghost" onClick={closeDialog}>取消</Button>
          <Button variant="primary" disabled={!valid} loading={busy} onClick={() => void submit()}>
            {login ? "登录" : "解锁"}
          </Button>
        </div>
      </div>
    </div>
  );
}
