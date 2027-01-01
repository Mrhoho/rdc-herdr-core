# Nearshell 构建与 CLI 契约

状态：A1–A5 已实现；Linux 远端构建（寻址、生命周期、程序环境、`build-remote.py`、`nhc install`）已实现，由 Linux 测试验证；core 经 ssh 管理别的机器（hub：拨号、安装、镜像与中继）已于 2026-12-20 删除，机器由 Nearshell 的主机节点服务管理、各端直连每台机器的 core。发行前须通过锁定源码构建与组 A 契约矩阵。日期：2026-12-20。

目标：保持默认构建的上游命令与寻址行为，提供独立的 Nearshell 分发身份和私有路径。连接生命周期修复及附加的 build 字段适用于所有构建。

## 构建

默认 `cargo build --bin herdr-core` 保持 `hc` 命令名称及 HC_SESSION、HC_SOCKET、XDG 规则。

Nearshell 使用 `cargo build --locked --features managed --bin nhc`（只支持 macOS）。`managed` 隐含 `nearshell`：`nearshell` 负责身份隔离（`nhc` 命名、私有寻址、拒绝地址覆盖、禁用上游分发、构建身份必填与 `config` 后缀，`nhc` 目标也只要求它）；`managed` 再加 launchd 生命周期（[下文](#managed-lifecycle-launch-agent)）与 `[programs]` 程序环境。只开 `nearshell` 不开 `managed` 的是[远端构建](#远端构建linux)，`build.rs` 只允许 Linux 目标，其他目标构建失败。必须在构建环境指定：

| 变量 | 契约 |
|---|---|
| `NEARSHELL_CORE_COMMIT` | 完整的 40 位 Git commit；发行构建由构建脚本保证源码与之匹配 |
| `NEARSHELL_CORE_PATCHSET` | 与锁定源码实际具备能力一致的补丁契约版本 |
| `NEARSHELL_CORE_RELEASE_SEQ` | 分配给该发行物的正整数，单调递增；不从 semver 推断 |
| `NEARSHELL_CORE_CONFIG` | `dev` 或 `release` |
| `NEARSHELL_CORE_BUNDLE_ID` | 对应 App 的 bundle ID；Dev 必须与 Release 分开 |

`build-info --json` 直接输出 `{commit, patchset, releaseSeq, config}`；不解析路径、不连 core、不自启，运行时同名环境变量不能改变它。`hello.build` 与 `server.status.build` 描述正在运行的二进制。`config` 为 `<dev|release>:<bundle-id>`，远端构建再带 `:remote`，测试构建的 `:scratch-test` 始终在最后（`dev:<bundle-id>:remote:scratch-test`）。格式只在 `crates/herdr-core/src/build_identity.rs` 写一次，`build.rs` 直接引用它。未提供发行参数的默认开发构建是 `unversioned` / `a1-dev` / 0 / `upstream`，不得当作发行身份。身份不是签名或内容哈希，后续 App 仍须验证发行物。

Cargo 启用 feature 会影响整个 crate；分发时只取 `cargo build --bin nhc` 指定的产物，不分发同次构建的 `herdr-core`。

发行构建使用 [managed universal 构建脚本](../scripts/managed-release.md)，分别指定 Release/Dev 的 bundle ID 与 config。

## 地址

managed 构建通过当前 OS 账户的 home 目录读取：

- `~/Library/Application Support/<bundle-id>/config/herdr-core/config.toml`
- state：同根的 `state/herdr-core/default/`
- config 必须明确给出 `socket`：Release 为 `/tmp/nearshell-<uid>-r/c.sock`，Dev 为 `/tmp/nearshell-<uid>-d/c.sock`。

HC_SESSION、HC_SOCKET 只要存在（包括空值）就返回 `managed_address_override`；`connect --session` 也被拒绝。HOME 与 XDG 环境不改变地址。config 缺失、语法错误、socket 缺失/非法、路径过长返回 `managed_config`，不会回退上游默认路径。socket 父目录必须属于当前用户、mode 0700、不是符号链接；不存在时创建，不修复已有的不安全目录。为派生 holder socket 预留长度。

`managed-test` 即 `managed` 加 `nearshell-test`；测试根覆盖由 `nearshell-test` 提供，必须给出绝对路径 `NEARSHELL_HC_TEST_ROOT`，config/state 使用上述相对结构，socket 必须位于 scratch 内。没有这个变量时拒绝运行，不回退产品路径。此开关不编入生产 managed 构建；测试构建身份有明显后缀，不能分发。

## 命名与隔离

Nearshell CLI 的版本前缀、help、skill、固定提示与内置模板说明使用 `nhc`。用户模板、程序输出、协议标签与数据键保持原值。上游下载器及向上游安装目录复制二进制的功能返回 `managed_distribution`，防止写入用户自装副本；`update` 不带 `--from` 在任何动作之前就返回它（上游会先重启较旧的 core）。远端构建的 `update`（带不带 `--from` 都一样）同样在任何动作之前返回 `managed_distribution`：远端 core 只经它自己的[安装](#远端-core-的安装nhc-install)替换。managed 的 launchd 生命周期及程序环境契约见下文。

所有 Nearshell 构建使用自己的名字：systemd 单元 `nearshell-<serve|hold>-<随机>` 与关机守护单元 `nearshell-shutdown-<hash>.service`，“没有 systemd 用户管理器”的提示以 `nhc:` 开头，替换二进制的临时文件为 `.nhc.new.<pid>`，远端“未安装”标记为 `the Nearshell remote core is not installed here`，`hc_missing` 的提示指向在 Nearshell 里添加机器。默认构建保持 `hc-…`、`.herdr-core.new.*` 与上游文案。

测试钩子与计时变量（`HC_SSH`、`HC_HOLDER_GRACE_MS`、`HC_RECONNECT_MS`、`HC_SPAWN_MS`、`HC_HEARTBEAT_MS`、`HC_FOREGROUND_MS`、`HC_RETAIN_MS`、`HC_READY_MS`、`HC_STITCH_MS`、`HC_QUIET_MS`、`HC_DRAFT_MS`、`HC_STARTED_MS`、`HC_SETTLE_MS`、`HC_IMAGE_ANSWER_MS`）统一经 `tuning` 读取：非测试的 Nearshell 构建（managed 与远端）一律忽略，测试构建与默认构建照旧。

## 连接与验证

连接关闭在 Core 状态锁下撤销 admission 并回收 viewer/订阅；迟到的 attach/subscribe 返回 `connection_closed`，不能重新登记。已受理的其他 RPC 保留原有完成语义，死连接上的迟到回复被丢弃。headless 尺寸恢复及队列回收由确定性测试覆盖。

默认验证：`cargo test --locked`、`just check`、`just docs-check`。额外验证 managed 代码：`cargo test --locked -p herdr-core --features managed-test --lib --test managed`。远端构建在 Linux 上用 `just remote-check`（`scripts/check-remote.sh`）：clippy、lib 单元测试、`tests/remote_build.rs`、`tests/remote_install.rs`、`tests/agents.rs` 与 `tests/notify.rs`。上游集成套件刻意使用 HC_SESSION，不适用于 Nearshell feature；单独运行默认套件及上述套件。

## 远端构建（Linux）

`cargo build --locked --features nearshell --bin nhc`（不开 `managed`），只构建 `nhc`。它是一台机器自己的 core，由那台机器上的主机节点服务（`nearshell-node`）安装、启动并接入：身份隔离同 managed，生命周期与程序环境沿用上游。安装见[远端 core 的安装](#远端-core-的安装nhc-install)。

### 地址

| 项 | 位置 |
|---|---|
| 根目录 | `<账户 home>/.local/share/nearshell/<bundle-id>/`，新建时 0700 |
| 二进制（安装后） | `<根>/bin/nhc` |
| 配置（可选） | `<根>/config/herdr-core/config.toml`，缺失即默认值；模板在同目录的 `templates/` |
| 状态 | `<根>/state/herdr-core/default/` |
| socket | `/tmp/nearshell-<uid>-<bundle-id 的 sha256 前 8 位十六进制>/c.sock`，holder socket 在同目录 |

home 取自账户数据库（`getpwuid_r`），不读 `HOME`；XDG 变量不改变任何位置；配置里的 `socket` 不被采纳，拨号端与 core 因此总能算出同一个地址。socket 目录不存在时以 0700 创建；已存在但不属于当前用户、不是 0700 或是符号链接时返回 `nearshell_socket_dir`，不修复。`HC_SESSION`、`HC_SOCKET` 只要存在（包括空值）就返回 `managed_address_override`，`connect --session` 在解析路径之前被拒绝。账户数据库没有可用 home（或测试根缺失、socket 路径超长）返回 `nearshell_address`。

`nearshell-test` 下根目录取自绝对路径 `NEARSHELL_HC_TEST_ROOT`（不存在时以 0700 创建），socket 固定在 `<根>/run/c.sock`；没有这个变量时拒绝运行，不回退产品路径。

### 生命周期

与上游相同：`connect` 及其他普通命令在 core 未运行时启动它（Linux 有 systemd 用户管理器时作为用户服务，否则作为独立进程），holder 在 core 崩溃后把它拉起；`server restart`、`server stop` 不需要任何凭据，重启期间 PTY 由 holder 保留；linger 处理与 `keeps_running_after_logout` 照上游；`restart --fresh` 与重启环境可用。

Linux 上 holder 的服务（systemd 243 起）带 `Delegate=memory`：holder 启动时把自己移进服务下的 `holder` 控制组，每个终端的程序进各自的 `terminal-<编号>`（`src/platform/linux_groups.rs`）。systemd-oomd 只整组结束最末级的控制组，所以内存不足时只结束占用最多的那个终端，其他终端与 holder 不受影响；以前全部终端同在一组，会一起结束。终端结束且没有留下进程时删掉它的组。没有 systemd 用户管理器、不是统一层级（cgroup v2）或没有 memory 控制器时与以前相同；更新前已在运行的 holder 不改变：更新后新开的终端用新的 holder，已开着的要重开才有自己的组。由 `scripts/check-memory-groups.sh`（CI，真实的 systemd-oomd）验证。

core 与 holder 的启动环境不继承任何 `HC_*`（只保留 core 自己设置的 `HC_RUNTIME`），包括 SSH 首次启动时从登录 shell 导入的变量；`HC_SESSION`、`HC_SOCKET` 始终列入 systemd 的 `UnsetEnvironment`，用户管理器里的同名变量也进不了服务。重启恢复的环境同样去掉 `HC_*`。

core 仍持有 `core.lock`、但它的 socket 路径已经不存在（`/tmp` 清理工具删除，或登录会话有独立的 `/tmp`）时，等待 15 秒后返回 `nearshell_socket_lost`，提示停止那个 `nhc serve` 进程后重试；以前只报 “core did not stop or start”。

### 程序环境

run、keep（替换 shell）与 exec 走上游的 `child_env` 与 exec 环境，不支持 `[programs]`：core 环境与 per-call env 里的 `HC_*` 先全部去掉，合并后注入 `NEARSHELL_HC=<根>/bin/nhc`，并把 `<根>/bin` 前置到 `PATH`（已有的同名项先移除，`PATH` 缺失时补 `/usr/local/bin:/usr/bin:/bin`），最后 run/keep 加终端身份（`HC_TERMINAL_ID`、`HC_TERMINAL_SOCKET`、`HC_SCOPE`、`PWD`），exec 加 `HC_SCOPE` 与 `PWD`。这些只进入子进程环境，core 自己的环境（重启时保存并恢复）不变。等待型 run 仍注入 `PAGER=cat` 等。用户自己的 `hc` 在远端终端里照常可用并连到用户自己的 core，两边互相看不到对方的终端。

### 构建制品

`scripts/build-remote.py` 与 `build-managed.py` 用同一套干净快照与身份参数（commit、patchset、release-seq、config、bundle-id），另须指定目标（`x86_64-unknown-linux-musl` 或 `aarch64-unknown-linux-musl`；目标参数可重复，同一输出目录放多个目标），Cargo 缓存目录可选：

```sh
python3 -B scripts/build-remote.py --commit "$(git rev-parse HEAD)" --patchset <patchset> --release-seq <n> --config dev --bundle-id <bundle-id> --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl --output <新目录>
```

`build-remote.py --test`（只能与 `build-remote.py --config dev` 同用）得到 nearshell-test 载荷：config 带 `:scratch-test` 后缀，运行时要有 `NEARSHELL_HC_TEST_ROOT`，不能分发。产出每个目标的 `<输出>/nhc-<target>` 与一个 `manifest.json`（`schemaVersion` 2，`entries` 每项为 `target`、`file`、`bytes`、`sha256`、`build`、`executed`）；manifest 另记源码 commit、子模块、驱动脚本 hash、工具链与 profile。macOS 上交叉编译、Linux 上原生构建用同一条命令：release profile（strip），rustc 自带的 `rust-lld` 链接，sha1 GNU build id，Cargo home 重映射为 `/nearshell/cargo`；工作区路径本来就是相对路径，因此同一 commit 在同一种主机上换源码目录构建，字节相同。macOS 交叉产物与 Linux 原生产物不保证逐字节相同（两边 `rust-lld` 写入的版本注释与字符串段顺序不同），所以制品只按各自 manifest 的 `sha256` 认定，不跨主机比对。能在本机运行的目标（同架构 Linux）由脚本执行 `build-info --json` 核对；交叉产物的 `build` 按构建参数写入，`executed:false`，真实身份由安装时的候选二进制报告。CI 的 `nearshell.yml` 在 Linux runner 上用 CI 身份原生构建两个目标，打包前核对 manifest 只有本目标一项、`executed:true` 且 `sha256` 与产物一致；`remote` 任务运行 `scripts/check-remote.sh`。

## 远端构建（Windows）

状态：实现中（2026-12-22），由 `nearshell.yml` 的 `windows-build` 与 `windows-test` 验证。

同一远端构建（`nearshell`，不开 `managed`）在 Windows 上：`nhc.exe` 在 Linux（或 macOS）上以 MinGW（UCRT）交叉编译，随包带 ConPTY；生命周期、程序环境与安装同 Linux，下面只列不同之处。

### 地址

| 项 | 位置 |
|---|---|
| 根目录 | `<账户的 Local AppData>\nearshell\<bundle-id>\`（取账户的已知文件夹，不读环境变量） |
| 二进制（安装后） | `<根>\bin\nhc.exe`，ConPTY 在 `<根>\bin\conpty\conpty.dll` 与 `<根>\bin\conpty\x64\OpenConsole.exe` |
| core 管道 | `\\.\pipe\nearshell-<用户 SID>-<bundle-id 的 sha256 前 8 位十六进制>-c`，holder 管道在它后面加 `.holder.sock` / `.holder.<id>.sock` |

`nearshell-test` 下根目录同样取自 `NEARSHELL_HC_TEST_ROOT`，管道名为 `nearshell-test-<用户 SID>-<小写根路径的 sha256 前 8 位>-c`。

根目录不存在时以受保护的 DACL（只给本用户与 SYSTEM，向下继承）新建；已存在的只核对，不修：属主须为本用户或 Administrators，DACL 的每条允许项只能给本用户、SYSTEM 或 Administrators（拒绝项不论，未知类型的项与空 DACL 视为对外开放），否则返回 `state_dir_insecure`。

### 管道与谁可以连

- 管道的安全描述符为 `O:<用户 SID>D:P(A;;GA;;;SY)(A;;GA;;;<用户 SID>)S:(ML;;NRNW;;;<HI 或 ME>)`：属主写明（提升的进程默认属主是 Administrators），完整性标签同上游（提升的 core 只让提升的客户端连）。
- 每次拨号打开管道后核对属主（`EqualSid`，与本线程的令牌比，没有线程令牌时与进程令牌比）：不是本用户就是另一账户占了这个名字。
- 错误码：

| 情形 | 错误码 |
|---|---|
| 管道属主不是本用户（打开成功后核对）；拒绝访问后以 `READ_CONTROL` 读到属主为他人 | `pipe_name_taken` |
| 拒绝访问，读到属主是本用户（提升窗口里起的 core，本进程未提升） | `pipe_access_denied`，提示在提升窗口里停止它或在普通窗口重试 |
| 拒绝访问，读不到属主 | `pipe_access_denied`，提示两种可能（提升窗口里的 core，或另一账户占名） |

- 中完整性的进程以 `READ_CONTROL` 通常读不到提升（HI）管道的属主，所以提升窗口里的 core 多半落在第三行的合并提示；第二行只在属主可读时出现。
- core 与 holder 建管道时首个实例被拒，按同样的规则读占用者的属主再报码。
- `server stop`、`server restart` 与安装问“有没有运行中的 core”时，管道在但被拒同样报上面的码，不当成没有 core：有提升的 core 在跑时安装不换文件、不报成功。

### 谁可以起 core

防的是**意外**起出提升的、或脱离桌面登录的 core（之后服务的普通完整性节点连不上它，或它在会话 0 里不随注销结束、它起的窗口程序看不见），不是对抗同一用户的管理员。

- 规则（产品构建；`nearshell-test` 见下）：进程**主令牌**同时满足四条才起 core——含 `INTERACTIVE`（S-1-5-4，且不是仅拒绝）；所在会话不是 0（`TokenSessionId`）；提升类型不是 `TokenElevationTypeFull`；完整性不低于 Medium 且不是 AppContainer（`TokenIntegrityLevel`、`TokenIsAppContainer`）。隐式与显式（`server start`/`restart`）一律，没有旗标。读不到令牌或 job 时这一次按不允许，码为 `start_context_unreadable`（附 OS 错误号；与规则的拒绝分开：holder 遇到它照常按退避重试）。判定读主令牌：线程模拟不改变起出来的 core 是谁（属主核对仍按线程令牌，见上）。
- 于是：桌面上的普通窗口与 Nearshell 的服务（登录任务，`Limited`）、关了 UAC 或内置 Administrator 在桌面上（`Default`，节点同为 High）起；ssh（NETWORK、会话 0）、服务、WinRM、批处理与 S4U 任务（无 `INTERACTIVE`）、从会话 0 用凭据新建的交互登录（`runas`/`Start-Process -Credential`，会话 0）、管理员窗口（`Full`）、桌面上的沙盒进程（Low、Untrusted 完整性或 AppContainer：它们本也过不了根目录 ACL 与管道标签，这里先给出清楚的码）不起。判定表在 `platform/windows_vectors.json` 的 `start`，宿主服务读同一张表。
- 三处判定：
  1. `serve` 自身（权威）：`core_preflight` 之后、建状态目录、拿 `core.lock`、建管道之前。被拒时向 stderr 写固定码（`--json` 时是一行 JSON 错误）并以非零码退出；客户端与 holder 起的 `serve` 的 stderr 进 `core.log`。直接敲 `nhc serve`、holder 重启、其他启动器都过这一处。
  2. 客户端起 core 之前（`spawn_core`：隐式、`server start`、`server restart` 之后）：立即返回 `core_unavailable`，不等起 core 的超时。
  3. holder 重启 core 之前：规则拒绝（`core_unavailable`）时在 `holder.log` 记一行并不再重试，终端留在 holder 里，等允许的上下文里起的 core 接管；其他失败（`start_context_unreadable`、`core_job_bound`）记一行后按退避（封顶 60 s）再试。
- 可以交出、不能起：被拒的上下文可以连已有的 core，可以让它以交接方式退出，自己不起新的：
  - `server start`：已有 core 时只连上并报状态，不判定；没有 core 时被拒。
  - `server restart`：先读 core 的 `server.status`（它的 pid 与已连接的 `holders` 及其 pid），发 `server.restart`（core 退出、holder 保留终端），然后只轮询“有没有**另一个 pid** 的 core 在答”（每次询问最多等 5 s，没答就算还没回来），最多 75 s（holder 在 grace 3 s 后用它自己的令牌重启 core，连续重启退避翻倍、封顶 60 s）：回来就报它的状态；交接前没有已连接的 holder，或列出的 holder 进程都已退出（holder 在手里没有终端时随 core 退出），就不再等，报 `{"stopped": true, "starts_on_next_connection": true}`；holder 还在而 75 s 内没起回报 `unavailable`。判据是 holder，不是活着的终端数：有终端记录而 holder 已不在时没有谁会起回 core，holder 手里只剩已退出、未收尾的终端时它仍会起回。stderr 是终端时每 5 s 打印一行进度。
  - `server restart --fresh`：先拒绝、不动作（不论有没有 core）：它会把调用者的环境写给下一个 core。这是客户端的护栏，防的是意外：core 对同一用户的管道客户端照常接受 `server.restart` 带的环境（被拒的上下文用原始 RPC 或别处的旧 `nhc` 仍能写进去），与同一用户本可直接写状态目录一样，不在防护范围内。
  - 安装（`install`）见下面“ConPTY 与安装”。
  - `server stop` 照常（停不是起；holder 结束全部终端里的程序后退出）。
- 过渡情形：这条规则之前的构建从被拒的上下文（ssh：High、会话 0）起的 core 留下的 holder 跑的是旧代码，重启时不判定。交接后它约每分钟起一次 `serve`，每次都被新 `serve` 自己拒绝（`core.log` 约每分钟一行），交接一方等满 75 s 报未起回。处理：在原来的上下文里（同样经 ssh）执行 `nhc server stop`（结束这些终端与 holder），或重启机器；之后由桌面或服务起 core。
- 拒绝码：`core_unavailable`，提示在桌面上的普通窗口运行或等这台机器的 Nearshell 服务起 core。上游“经 ssh、提升且该用户有桌面会话时不隐式起”的检查与提示在 nearshell 构建里不再出现（新规则涵盖它）。
- `nearshell-test`：测试在 cargo 的 job 里跑（关闭即杀），所以测试构建不读令牌与 job，而从 `NEARSHELL_TEST_START_CONTEXT` 读（`<interactive 0|1>:<会话号>:<default|full|limited>[:<job 限制位十六进制，或 - 表示不在 job 里>[:<完整性：untrusted|low|medium|medium_plus|high|system|appcontainer>]]`，完整性不写时为 medium，或 `@<文件>`，文件内容同前；不设时按桌面普通窗口），判定逻辑与产品相同。

### core 不能活在关闭即杀的 job 里（`core_job_bound`）

- `serve` 在同一处（令牌判定之后）读自己**直属** job（`IsProcessInJob` + `QueryInformationJobObject(NULL, …)`）的限制位：带 `KILL_ON_JOB_CLOSE` 就以 `core_job_bound` 拒绝（`core.log` 里有这一行），不论它怎么进去的。holder 等其他派生不查。
- 客户端起 core 之前预检自己的直属 job：关闭即杀、且既不许脱离（`BREAKAWAY_OK`）也不静默脱离（`SILENT_BREAKAWAY_OK`）时，起出的 core 必然留在里面，直接返回 `core_job_bound`。允许脱离时 core 带 `CREATE_BREAKAWAY_FROM_JOB` 离开它、落到外一层，由 `serve` 自查兜底：外一层若关闭即杀，客户端只能等到起 core 的超时（15 s）后报 `unavailable`，原因在 `core.log`。判定表在 `windows_vectors.json` 的 `jobs`。
- 已知盲区：只读得到直属 job；直属 job 不关闭即杀、再外一层关闭即杀时查不出。未见真实例子。
- 会误伤的情形：在“关闭即杀且不许脱离”的启动器（哪些启动器如此未核对）的终端里手工运行 `nhc` 且还没有 core 时报 `core_job_bound`：先让服务起 core（或在普通窗口 `nhc server start`），之后这里的 `nhc` 只连已有的 core。holder 不预先知道 `serve` 会被 job 拒绝，会按退避（封顶 60 s）重试，`core.log` 约每分钟一行；这时终端程序仍在，在桌面普通窗口运行 `nhc` 即可接上。
- 计划任务的进程在所有任务共享的 job 里（不关闭即杀、不许脱离，Windows 10 22H2 上以 `/Run` 与时间触发实测），core 留在其中，不受这条检查影响。

### 执行速度限速

core 与 holder 启动时关掉本进程的执行速度限速（`SetProcessInformation(ProcessPowerThrottling)`，EcoQoS）：设备的输入不因桌面焦点在别处而变慢。只设不读（Windows 10 读不回来）；子进程是否继承未核对，所以两者各自设。

### ConPTY 与安装

- `nhc.exe` 编进它所用 ConPTY 两个文件的 sha256（`remote_build::CONPTY`，与 `scripts/fetch-conpty.ps1`、`fetch-conpty.py` 钉住的相同）。起 core 之前（隐式或 `server start`）客户端先按自己的钉核对，缺失或不符直接返回 `conpty_missing`；core 启动时再按它自己的钉核对一次（权威，失败只写 `core.log`）。holder 重启 core 时不查 ConPTY：它起的可能是更新后的新构建，旁边是新构建钉的（甚至换了布局的）ConPTY，旧 holder 的钉与文件名单都对不上；新 core 缺 ConPTY 时自己以 `conpty_missing` 退出（写进 `core.log`），holder 按退避再试，不会空转。起终端时同样不回退系统自带的 ConPTY，那时 ConPTY 不在报 `spawn_failed`，消息以 `conpty_missing:` 开头。
- 安装时 `nhc.exe` 与 `conpty\…` 一起暂存在 `<根>\bin\.nhc.new.<pid>\`，从那里运行 `nhc.exe install --from <它自己> --expect <hex>`。在 `install.lock`（`LockFileEx`）下核对暂存的 ConPTY，再把三个文件成组换入：已有的逐个改名为 `<名>.nhc.old.<pid>-<8 位十六进制>`，新文件改名放入，任何一步失败全部换回；某个旧文件放不回原处时改名为 `<名>.nhc.keep.<标记>` 保留并写进错误（清理不删它）。仍在运行的旧 holder 与旧终端继续使用改名后的文件。之后照 Linux 重启 core（Windows 上用 `server start` 起新 core 核对）；本进程不能起 core 时（见“谁可以起 core”：ssh、管理员窗口，或 job 预检不过）改走交接（判据同上面的 `server restart`）：先读 core 的状态，发 `server.restart`，有 holder 时最多等 75 s 让它从记下的原路径（`<根>\bin\nhc.exe`，已是新文件）起回另一个 pid 的 core，核对它跑的是候选构建（结果多一个字段 `"handover": "holder"`，`restarted` 为 true；起回的不是候选报 `install_unverified`；holder 在而 75 s 内没起回也报 `install_unverified`，说明 holder 没有起回、文件已换好）；没有 holder（或 holder 都已退出）时文件已是候选，下一条允许的连接起它，这是成功（`"handover": "next_connection"`，`restarted` 为 false）。能起 core 时结果没有 `handover` 字段，与以前相同。暂存里缺 ConPTY 时安装返回 `conpty_missing`；已装同一构建但 `bin\conpty` 缺失或不符时照常成组换入。每次安装清掉不再被占用、原名处已有文件的 `.nhc.old.` 文件与陈旧的暂存目录（原名处没有文件的旧副本不删）。

### 程序环境

`Path` 不区分大小写：所有大小写变体合并为唯一一个 `Path`，`<根>\bin` 在最前，按不区分大小写去重，以 `;` 连接；`NEARSHELL_HC` 指向 `<根>\bin\nhc.exe`；没有 `Path` 时只有 `<根>\bin`，不补 Unix 默认目录。终端的目录在建终端时（`run`、布局等调用方给的 cwd；在拿 core 的锁之前展开一次，存下的、显示的与子进程的工作目录和 `PWD` 是同一个值）、前台程序的 cwd 与 home 都先展开 8.3 短路径；列表项自动名与 home 的比较在 Windows 上不区分大小写。

### framed 连接的输入结束

输入结束（Unix 半关，Windows 的 `END`）后，core 不再读新请求。查看端（含经本 core 看别的机器的）与事件订阅在输入结束时即离开，之后才执行的 attach 与订阅答 `connection_closed`；机器执行与 put 随输入结束。已读到的其他调用答完、排队的答复写完再关，整个收尾最多 5 秒。读出错、写端断开（包括收尾期间答复写不出去）、core 结束连接时立即拆除。

命名管道不能半关。Windows core 在 hello 的 `features` 里列出 `input-end`，读通道 0 的 `END` 帧（kind 7，空负载）并与半关同样处理；`nhc connect` 在 framed 输入于帧边界结束且 core 列出该特性时发 `END`，然后读到 core 关闭为止，否则照旧在答复收齐后断开。见 `schema/README.md`。

### 按键（win32-input-mode）

ConPTY 在每个终端开头请求 win32-input-mode（`CSI ?9001h`），core 记在终端上（`win32_input`）。随包 ConPTY 对这类终端把 VT 字节再翻成按键：Esc 与 Alt+Backspace 到不了读控制台记录的程序，Ctrl+Space、Ctrl+/ 变成别的键。所以在 Windows 主机上，core 自己发的按键（`terminal.keys`、`terminal.interrupt`、模板的提交与停止键）按下面选编码：

1. 程序推了 kitty 键盘标志：照旧按 kitty 编码（Ghostty 编码器）。
2. 否则终端开着 9001：具名键（Enter、Esc、Tab、Backspace、方向、Home/End、Insert/Delete、PageUp/PageDown、F1–F12）与带 Ctrl 或 Alt 的键发 9001 按键事件 `CSI Vk;Sc;Uc;Kd;Cs;Rc _`，按下、抬起各一个（美式布局的虚拟键码与扫描码；`Uc` 是 Windows 对该键与所按 Shift、Ctrl 给出的字符，Alt 不加字符，Ctrl+Alt 组合的 `Uc` 尚未在 Windows 上核对；`Cs` 为 Shift 0x10、左 Ctrl 0x8、左 Alt 0x2、扩展键 0x100）。不带 Ctrl/Alt 的可打印字符（含 Shift 得到的大写与符号）仍按 UTF-8 文本发；带 Super 的键没有对应事件，按 VT 发。
3. 否则照旧发 VT 字节。

只看主机平台：Linux 与 macOS 上的终端也可能见到 `CSI ?9001h`（在里面 ssh 到 Windows，或打印一份含 ConPTY 输出的日志），那里照旧把模式转给查看端，core 发的按键、首帧与重绘一字不变，也不清 kitty 标志。

取舍：开着 VT 输入、没推 kitty 标志的程序（如 Node 的 raw 模式）收到的 9001 事件由 ConPTY 转回 VT 字节，Shift+Enter 到达时是 `\r`（与 Enter 相同），Ctrl+Enter 是 `\n`；若发 Ghostty 的 VT 编码，`CSI 27;2;13~`、`CSI 27;5;13~` 会原样到达这类程序，两键可以区分。读控制台记录的程序需要按键事件，core 对两类程序发同一种编码，Shift+Enter、Ctrl+Enter 不单列例外。

全部键的字节见 `crates/herdr-core/src/keys_win32_vectors.json`（客户端共用；`measured` 为在 Windows 上实测读对的键，其余由 Windows 单元测试与 `MapVirtualKeyExW`/`ToUnicodeEx` 核对）。查看端自己发的按键不经过这里。

Ctrl+C：Windows CI 实测 9001 的 Ctrl+C 事件与 VT 的 `0x03` 都能打断 pwsh 与 cmd 里的 `ping -t`（交给 Windows 处理 Ctrl+C 的程序），所以 Ctrl+C 不单列例外，同样发 9001 事件（`tests/windows_keys.rs`）。

改大小：ConPTY 自己有一份屏幕，没有历史；改大小时它自行回流，不发任何输出，之后的输出都按它的结果定位。所以 Windows 上 core 的屏幕照它的规则变（`crates/ghostty-vt/src/conpty.rs`）：变高时在底部添空行，不从历史拉回；放不下的行进历史；备用屏不回流。查看端自己先回流的那份只是暂时的，以改大小后的重绘为准。改大小时还在路上的输出是按旧尺寸排的，那一屏可能不符，到程序重画为止；core 崩溃后从最近的输出重建的屏幕，若其间改过大小，也是如此。Linux 与 macOS 不变。`tests/windows_resize.rs` 与随包 ConPTY 自己的屏幕逐行核对。

kitty 标志残留：程序推了 kitty 标志后被杀或崩溃、没有弹出，标志会留在屏幕上，回到的 pwsh、cmd、Windows PowerShell 会把 Esc 读成文字。只对 Windows 主机上开着 9001 的终端：程序推或设了标志（`CSI > … u`、`CSI = … u`，或终端重置）后，core 记下第一次采样时在前台的程序（pid 与创建时间）；该程序已退出、前台回到终端自己的 shell（根 shell，在提示符处）、且终端的作业里除根 shell 与控制台宿主（conhost、OpenConsole）外已没有别的进程时（holder 随前台一起报告；读不全或读不出某个进程时按还有算），在解析处于两个序列之间、且没有在拼接读取时，原地清掉 core 两屏的 kitty 标志（模式 47 切过去再切回，内容与光标不变）。最后一条防的是：推标志的其实是前台程序启动的进程，前台程序被单独杀掉后它还在用这些标志。查看端：在线只发作用于当前屏的 `CSI =0;1u`，不切屏；另一屏也有标志（或在线那条没发出去）时再给它一次整帧重绘：用 marks 的查看端排 `Resync`，不用 marks 的把首帧作为数据发给它（同落后时的做法），正等改尺寸重绘的查看端不另发（那次重绘带出）；9001 终端的首帧与整帧重绘一律以 `CSI ?1049h CSI =A;1u CSI ?1049l CSI =0;1u` 开头，先把查看端两屏的标志设成 core 的再画（重绘本身只带出当前屏的标志；core 在主屏时 `A` 是它备用屏的标志，在备用屏时为 0。`A` 在重绘时从副本读：首帧拷一份屏幕；marks 的重绘任务在线程里另恢复一份快照，读完即丢，用来画的那份不切屏，光标的超链接与未完的序列照旧）。推标志时前台就是 shell（推的程序已在一次采样内结束，或 shell 不等它）时不知道是谁推的，不清；推标志的程序还在而前台短暂回到 shell 时也不清。实测 pwsh、cmd、Windows PowerShell 自己不推 kitty 标志。Linux 与 macOS 上 shell 会自己推（fish），不清。有查看端在追赶（补发它错过的超长序列）时，那段输出里推的标志不记作残留，不清。

shell 的判定（Windows）：pwsh 与 powershell 带 `-Command`/`-c`、`-File`/`-f`、`-EncodedCommand`/`-e`、`-CommandWithArgs`/`-cwa`（不分大小写、`-` 或 `/`、可带 `:值`，接受无歧义的前缀缩写）或带一个不是参数的词时不算根 shell，同时带 `-NoExit` 仍算；`-NoLogo`、`-NoProfile`、`-ExecutionPolicy <值>` 等不影响；认不出的参数判为不是根。cmd 带 `/c`、`/r` 不算，`/k` 仍算。bash、sh 等 Unix shell（如 Git Bash）在 Windows 上照 Unix 的规则（带命令选项 `-c` 或脚本即不算）。

### 平台事实

`hello` 与 `server.status` 多两个字段：`platform`（`linux`、`macos`、`windows`）与 `ends_at_logout`（core 及其程序是否随用户注销结束）。Linux 取 `keeps_running_after_logout` 的反（未知时为 null）；Windows 按 core 所在会话：登录会话（会话号非 0，登录任务起的 core 即此）为 true，会话 0 为 false；macOS 为 null。Windows 上 `keeps_running_after_logout` 与 `logout_linger_user` 仍为 null（它们是 systemd 的 linger）。

### 构建与 CI

```sh
python3 -B scripts/build-windows.py --pins   # 钉住的 Rust、Zig、cargo-zigbuild 版本
python3 -B scripts/build-windows.py --commit "$(git rev-parse HEAD)" --patchset <patchset> --release-seq <n> --config dev --bundle-id <bundle-id> --output <新目录>
```

驱动用与 `build-remote.py` 相同的干净快照与身份规则，构建前断言工具链版本（同一个 Zig 既编 Ghostty 又做链接），以 `cargo zigbuild` 编 `x86_64-pc-windows-gnu` 的 `nhc.exe`，用 `scripts/check-imports.py --env gnu` 检查导入表（普通与延迟加载，DLL 须在写死的 Windows 自带名单内；MinGW 另许 UCRT；VC++ 与 MinGW 运行库一律拒绝），放上 ConPTY（`fetch-conpty.py`），写 `manifest.json`（`os`、`target`、`build`、`executed:false`、各文件 sha256、导入的 DLL、源码、驱动 hash、工具链、profile）。

CI：`windows-build`（Linux）按 `build-windows.py --pins` 装工具链，编产品 `nhc.exe`、默认与 `nearshell-test` 的 `herdr-core.exe`、lib 单元测试；`windows-test`（windows-2022 与 windows-2025 两项矩阵；后者与 Windows 11 24H2 同一代码基，在其上跑的部分只覆盖那一代内核与 ConPTY 的产品冒烟和单元测试，不代替 Windows 11 桌面）做导入表检查、产品冒烟（`--version`、`build-info`、ConPTY 下起终端、经管道连接、停止）、打印步骤进程的起 core 依据（令牌组、会话号、提升类型、直属 job 的限制位）、产品的起 core 规则（三种 job 与一个 S4U 任务里的 `ls`、`server start`、`serve`、`server restart --fresh` 被拒且没有 core）、MinGW 单元测试（含临时第二账户的抢注测试），并把交叉编出的 exe 换入本机编的集成测试（默认 exe：`windows`、`history`、`input_end`、`windows_keys`、`windows_resize`、`platform_facts`；`nearshell-test` exe：`windows_nearshell`、`layout`、`notify`、`agents`）。后一项（集成测试）只在 windows-2022 上跑：它在 runner 上以 MSVC 目标编测试框架，windows-2025 镜像的 Visual Studio（18，MSVC 14.52）的 STL 要求 Clang 22，Zig 0.16 自带的 Clang 编不过 ghostty 的 simdutf。

## 远端 core 的安装（`nhc install`）

状态：已实现，由 `tests/remote_install.rs`（Linux，`check-remote.sh`）验证。日期：2026-12-20。

机器上的远端 core 由那台机器上的 `nearshell-node service install` 安装与更新：它把新的 `nhc` 写到 `<根>/bin/.nhc.new.<pid>`，再在那里运行隐藏子命令 `nhc --json install --from <临时文件> --expect <hex>`（只在远端构建里存在；`<hex>` 为 `build-info --json` 输出的 hex 编码）。core 自己不再经 ssh 拨号、安装或更新别的机器（见[core 不管理机器](#core-不管理机器)）。实现在 `crates/herdr-core/src/landing.rs`。

- `--from` 必须是它自己、位于 `<根>/bin/` 且名字以 `.nhc.new.` 开头；自身身份必须等于期望身份参数给出的身份。
- 在 `<根>/install.lock` 上取排他 flock（并发安装排队）；删除 pid 已不存在且超过 60 秒未修改的 `.nhc.new.<pid>`。
- 已装的 `<根>/bin/nhc`（以 `build-info --json` 读取，缺失或无法运行视为未装）与正在运行的 core 各自按下表比较，不支持 `--force`；替换时原子 rename 到 `<根>/bin/nhc`；正在运行的 core 若不是这个身份，经 `server.restart`（终端留在 holder 里）重启到 `<根>/bin/nhc`，再以 `server status` 核对身份。
- 输出 `{build, was, replaced, restarted}`；`nearshell-node` 读 `replaced`，失败时显示错误的 `kind`、`message` 与 `hint`。
- 远端构建的上游 `update`（含 `--from`）返回 `managed_distribution`。

| 已装或正在运行 | 结果 |
|---|---|
| 没有，或无法运行 | 安装 |
| 同 config，`releaseSeq` 更小 | 替换（更新） |
| 与本副本相同 | 不替换；运行中的 core 不是这个身份时仍重启到它 |
| 同 config，`releaseSeq` 更大 | `machine_newer` |
| 同序号不同 `commit`/`patchset`，或 config 不同 | `build_conflict` |

| 错误码 | 消息 | 提示 |
|---|---|---|
| `remote_payload_build` | `this copy is <描述>, not <描述>` | `pass --expect with this copy's own build-info` |
| `machine_newer` | `a newer Nearshell remote core is here (release I; this copy: release C)` | `install a core of that release or newer` |
| `build_conflict` | `the remote core here is built as <config>, not <config>` 或 `another build of release N is here (<commit12> <patchset>; this copy: …)` | `not handled automatically: compare the build-info of both copies` |
| `install_failed` | `cannot open install.lock: …`、`cannot lock install.lock: …`、`cannot put it at <路径>: …` | `retry; nothing is replaced unless the install says so` |
| `install_unverified` | `installed, but after its restart the core here runs <描述\|no core>` | ``check `nhc server status` there; an update retries the restart`` |
| `invalid_params` | `install --from takes this nhc itself, sent to <bin> under a temp name`、`the --expect value is not a build identity` | — |

`<描述>` 为 `release <n> (<commit 前 12 位> <patchset>, <config>)`。

测试：单元测试覆盖替换判定、陈旧临时文件判定与期望身份参数的解析；`tests/remote_install.rs` 覆盖空根目录安装与陈旧临时文件清理、已是最新、损坏副本被替换且终端保留、期望身份不符与临时名之外的 `--from` 被拒、`update --from` 被拒；被忽略的矩阵测试用 `check-remote.sh` 冻结的四个身份覆盖旧版到新版更新且终端进程不变、降级与两种 `build_conflict` 拒绝（已装副本与仅运行中的 core 各一），以及两个并发安装在锁上排队、最终不留下旧版本与临时文件。

### 只判定：`nhc install --plan`

状态：已实现，由 `landing.rs` 单元测试、`tests/remote_install.rs`（Linux）与 `tests/windows_nearshell.rs`（Windows）验证。日期：2026-12-22。

主机服务在下载候选之前先问已装的 `<根>/bin/nhc`：`nhc --json install --plan --expect <hex>`（`<hex>` 同上；与 `install --from` 互斥）。它只判定、不动作：不起 core（只经已有连接问正在运行的 core 的 `server.status`，没有就当没有；所以在不许起 core 的上下文里也能用，例如 Windows 的 ssh 或管理员窗口）、不取 `install.lock`、不清理暂存、不换文件、不写文件；候选不需要在本机。与其他命令一样，解析根目录时若私有根目录或 socket 目录不存在会先建出空目录（已装的 `nhc` 在 `<根>/bin` 里，根目录总在）。

已装文件（`build-info --json`）与正在运行的 core 各自按上面那张表、用安装本身的同一段判定代码（`files_step`、`running_step`）比较，互不影响；`install --plan` 两边都报；真正安装时任一边被拒都整体停下、什么都不改（另一边的 `replace` 或 `restart` 也不做），先查运行中的 core，所以两边都被拒时报的是运行中一边的码。调用方据此：任一边为 `refused` 就按拒绝处理，不算要换 core。判定成功即退出 0，不论判定是什么；`install --expect` 不是构建身份 → `invalid_params`；同时给 `install --from` 与 `install --plan`、或两者都不给 → `usage`；已有 core 但连不上或读不到状态 → 那次连接或调用的错误码（与其他命令相同）。不认识 `install --plan` 的旧 `nhc` 报 `usage`，调用方按“要做事”处理。

输出（字段固定，没有的值为 `null`）：

| 字段 | 值 |
|---|---|
| `expect` | `install --expect` 给的构建身份 |
| `files` | `replace`（没有、无法运行、更旧的 release，或同一构建但 ConPTY 缺失或不符——只在 Windows）、`same`、`refused` |
| `files_refusal` | `files` 为 `refused` 时的码：`machine_newer` 或 `build_conflict`；否则 `null` |
| `installed` | 已装文件的构建身份；没有或无法运行为 `null` |
| `running` | `none`（没有 core 应答）、`same`、`restart`（运行中的不是候选，包括读不出构建身份的）、`refused` |
| `running_refusal` | `running` 为 `refused` 时的码；否则 `null` |
| `core` | 运行中 core 的构建身份；没有或读不出为 `null` |
| `holders` | `server.status` 的 `holders` 原样（每项 `pid`、`instance`、`current`、`terminals`）；没有 core 应答（或状态里没有这一项）时为 `null`（holder 可能仍在，只是问不到）；有没有 core 以 `running` 为准 |
| `terminals` | `server.status` 的 `live`（活终端数）；没有 core 应答（或状态里没有这一项）时为 `null` |

ConPTY 按运行 `install --plan` 的这个 `nhc` 自己钉住的 hash 核对；它就是已装文件时与安装的核对相同，换一个构建来问时最多多报 `replace`、不会把缺失的报成 `same`。真正落地时由暂存的新 `nhc` 用它自己的规则再判一次，两者不一致以落地为准。

## 布局、连接身份与归属

状态：布局是一级列表（2026-12-22 起，取代 Space 与 tab），由 `tests/layout.rs`（macOS managed-test、Linux 远端与 Windows 测试构建）与 `src/layout/` 单元测试验证；编辑与转换的结果与 App 的 Swift 实现按同一份夹具（`src/layout/testdata/item-edits.json`、`item-conversion.json`）对齐。日期：2026-12-22。只在 `nearshell` 构建里存在，默认构建与提交的 schema 不变。

### 布局

- 文档形状：列表项（`id`、`name`、`automaticName`、`colorIndex`、`generation`、`root`、`zoom`、`wasSpace`）按顺序排成一级列表，界面上称“终端”；每项一棵分割树（`id`、`terminal`、`axis`、`children`、`weights`、`adoption`、`displayName`），叶子是 pane；终端身份 `{coreID, address, createdMs}`。`automaticName` 仅为真时写出；`wasSpace` 只由转换写入。id 是调用方给的 UUID，存为大写。上限：每项 16 个 pane、深度 8，共 256 项、256 个节点，编辑后的 JSON 208 KiB；名字最多 64 个字形簇。
- 每个活终端要么在某一项里，要么在 `layout.get` 的 `background` 里（正在关闭的除外）。
- 存于 `<state>/items.json`（原子写，`{version, items, closing, converted}`）。写不进时编辑失败并保持原样。
- 布局只放本 core 的终端（另一台机器的终端在那台机器自己的 core 与布局里，经 `-m` 或直连）。读入时别的 core 的 pane 与待关闭项一律摘掉（兄弟保留原权重、单子分支折叠、代数加一、空的项去掉），在日志里记条数。
- 对账（每次终端变化后与每 30 秒）：终端结束或删除时 pane 摘除，兄弟保留原权重，单子分支折叠，代数加一；最后一个 pane 离开时该项消失。后台终端若有祖先在某一项里，就并入那一项（水平行追加一个平均权重的 pane，否则把根包一层），受 pane、深度与节点上限限制，放不下就留在后台；只并入 App 起的（`nearshell.owner=nearshell`）或为 pane 起的终端的后代。放不下新的 pane 或名字时，已结束的照样摘除。自动命名的项跟随第一个终端的当前目录（家目录显示 `~`），不改代数。
- 关闭：`layout.close` 先从布局里拿掉，再把终端记为待关闭，由后台逐个结束并删除（`createdMs` 不符即已不是那个终端）。

启动时读入（`src/layout/load.rs`；任何一种情形都不结束程序、不妨碍 core 启动，日志用固定码）：

| 情形 | 处理 |
|---|---|
| `items.json` 可读 | 直接用 |
| 没有 `items.json` | 读旧 core 的 `layout.json`（Space → tab）转换：每个 tab 成为一项，id、树、zoom、代数不变，按原顺序；仍在跟随 App 文档 `nearshell.layout` 的先按它最后读一次。名字、颜色规则见 `src/layout/convert.rs`。`layout.json` 从不改动，换回旧 core 时它按原样打开。写不进 `items.json` 时先在内存里用，下次启动重做，结果相同（`layout_converted`、`layout_save_failed`） |
| `items.json` 内容损坏、不合规则或是个目录 | 另存为 `items.json.bad`（再次损坏时取代上一份；这个名字被非空目录占着时用 `items.json.bad.2`），不回到更早的 `layout.json`，而是由带 `nearshell.pane` 或 `nearshell.owner` 标签的活终端各建一项（pane id 沿用标签），子终端由对账并回，其余在后台；`layout.json` 里正在关闭的不列出；分割、名字与顺序丢失（`layout_rebuilt`） |
| 没有 `items.json`，`layout.json` 内容损坏或不合规则 | 同样由标签重建；`layout.json` 留在原处 |
| `layout.json` 的版本与转换时记下的（`converted`）不同 | 换回过旧 core：`items.json` 已有的保持不变，旧布局里多出的项与终端加进来，那边仍显示的不再当作待关闭；已有项里多出的 pane，若是程序起的子终端且父终端在列表里就并入父终端所在的项，其余（包括手工放进去的、放不下的）各成一项（`layout_merged`） |
| 文件在，但系统暂时不给读（权限、IO、句柄用尽等），或坏文件无法另存 | 不当作损坏：每 100 ms 重试，共 5 次；仍不行 core 照常启动，见下（`layout_unread`）。`items.json` 可读而只有 `layout.json` 读不出时直接用前者，合并留到下次启动 |

暂时读不出期间没有布局：`layout.get`、`apply`、`create`、`close`、`takeover`、`release` 一律返回 `layout_unavailable`（此时没有归属可还），什么也不改、不启动，两个文件都不写，也不发 `layout` 事件。不给临时列表，是因为其中的项 id 与真列表不同，客户端会据此丢掉自己按 id 记下的内容（固定、最近、归属）；客户端收到这个码应保留原来的列表，等 `layout` 事件或自己重试。终端不受影响：`terminal.list`、`run`、`send`、`attach`（`nhc ls`、`run`、`attach`）照常按地址使用，此时不属于任何一项，谁都可以输入。core 每 2 秒再读一次，读到后布局恢复（`layout_read_again`）、版本加一并发 `layout` 事件，归属同 core 刚启动时一样全归本机；期间新起的终端留在后台或并入父终端。

| 方法 | 作用 | 错误 |
|---|---|---|
| `layout.get {items: true}` | `{version, items, background, owners}`：`background` 是本机没有 pane 显示、也不在关闭中的活终端 | `layout_unavailable`、`client_outdated` |
| `layout.apply {edits, take_over?}` | 一组编辑全部成功或都不改；`take_over`（hello feature `layout-take-over`）时先把各编辑 `expected` 里的项都归调用方，与编辑一起生效或都不生效（已完成的编辑不接管）；每个编辑列出它改的项及其 `generation`（排序改用 `order` 比较）；新建、分割与拆出若结果已在就当作已完成 | `conflict`、`invalid_params`、`capacity`、`not_owner`、`layout_unavailable`、`client_outdated` |
| `layout.create {edit, run}` | 在本机起一个终端并显示在新的一项或分割里；终端带标签 `nearshell.pane=<pane id>`，重试找回它而不是再起一个；期间布局变了则终端留在后台，返回 `conflict`；pane 已关闭或其终端已在别的 pane 里也是 `conflict` | 与 `layout.apply` 相同，另有 `invalid_params`（`run.on` 指向别的机器）、`spawn_failed` |
| `layout.close {panes, items, terminals, expected}` | 拿掉并结束其终端；`terminals` 结束后台终端（此时已被 pane 显示返回 `conflict`）；`expected` 列出调用方看到的项与 `generation`，有一个已变就整个不做（`conflict`）；已不在的 id、已结束的终端视为已关闭 | `invalid_params`、`conflict`、`layout_unavailable`、`client_outdated` |
| `layout.takeover {item, returning?}` | 调用方接管这一项（见归属）；`returning` 时只有这一项在调用方的 `returns` 里、连接又在前台才归它，否则什么也不改，以应答的 `owners` 为准 | `not_found`、`invalid_params`、`layout_unavailable`、`client_outdated` |
| `layout.presence {foreground}` | 调用方 App 进入后台或回到前台 | — |
| `layout.release {device}` | 设备不再允许连接：它接管的项归还本机；只接受未声明的连接 | `denied`、`layout_unavailable` |

编辑操作：`newItem`（可带 `insertAfter`、`automaticName`）、`split`（`zoomNewPane`）、`weights`、`swap`、`move`（`moveBefore`；源项空了就消失）、`detach`（把多个 pane 之一拆成自己的一项，紧跟在原项后面）、`zoom`、`renamePane`、`clearPaneName`、`renameItem`（空名字恢复自动名）、`reorderItem`。

版本不同步：`hello` 的 `flat-layout` 表示布局是列表，没有它的 core 仍是 Space 与 tab；同一个 `layout.get {items: true}` 发给旧 core 得到的是 `spaces`。反过来，这一代 core 的 `hello` 不再有 `machine-events`，要求它的旧 App 在握手时就判定版本不合；没有握手检查的旧 `nhc` 发来不带 `items` 的 `layout.get`、`layout.own` 或带 Space、tab 字段的请求时一律返回 `client_outdated`，什么也不改。新 `nhc` 遇到旧 core 见 [CLI](#cli)。

`events.subscribe {layout: true}` 的订阅者另收 `{"type":"layout","data":{"version":n}}`；这类事件不带 `seq`、不占共享序号，没要的订阅者收不到。后台终端变化时也发（版本号不变），订阅方重读 `layout.get` 即可。只要布局事件时，同时给 `docs` 一个不存在的名字，就不会收到终端事件。

### 连接身份

- `connection.declare {device, role}`（`device` 为 64 位小写十六进制，`role` 为 `admin` 或 `member`）只能是 plain 连接的第一条请求、只能一次；之后在 framed 模式下仍有效。错误：`declare_first`、`already_declared`、`invalid_params`。
- `nhc connect --device <指纹> --role <角色>`（help 中隐藏，供主机节点使用）先替对方声明并吞掉应答，再转发对方的字节。
- 未声明的连接代表本机用户。这是归属语义，不是对本机用户的安全边界。

### 归属

- 每一项默认归本机用户；设备经 `layout.takeover` 接管，或从声明了设备的连接新建一项时归它；本机新建的归本机，即使同一次调用里刚腾出的 id 原属设备；本机用户的连接接管则归还本机。`detach` 拆出的项继承原项的归属与离开计时，不论谁拆；`move` 只在归属相同的两项之间，否则 `not_owner`，整组编辑不做；带 `take_over` 时两项先归调用方。归属只在内存里，core 重启后（包括把旧布局转换成列表的那次启动）全部归本机。归属变化时布局版本加一并发 `layout` 事件。
- 设备的连接全部在后台（`layout.presence`）或全部断开时算离开，从第一次离开起 30 分钟后它的项归还本机，其间回到前台则取消；计时包括电脑睡眠的时间（macOS `CLOCK_MONOTONIC`、Linux `CLOCK_BOOTTIME`），醒来后 30 秒内补做。声明的连接起始为前台，接管时调用方的连接记为前台；声明后的第一条请求就是 `layout.presence {foreground: false}` 的连接从未算作前台（设备原有的离开计时不被重置），此后它的任何请求或断开都按普通规则计。
- 因离开满 30 分钟而归还本机的项，core 记得它原来的设备。布局应答给这台设备的连接带 `returns`（这些项的 id；没有时省略，只有 `layout.*` 的应答有）。设备真的显示其中一项时发 `layout.takeover {item, returning: true}`，该项就再归它，不必用户接管；光是连接、attach（App 会预先 attach 没显示的终端）或观看都不算。以下情况不再归还：其间本机用户在终端里输入过（未声明连接的 attach 流上的 DATA；AUTOMATIC_INPUT、FOCUS、RESIZE 不算，`terminal.send`、`keys`、`interrupt` 也不算：它们来自程序，不检查也不改变归属）；任何人接管过它，包括本机用户接管本来就归本机的项；设备被 `layout.release`；项已不在；core 重启。在后台的连接要不回。拆出的项继承这份记录，各自在显示时归还；`move` 的两项记录不同时，目标项不再归还。记录因输入或本机接管而消失时发 `layout` 事件，版本号不变。
- 输入：attach 流上的 DATA、AUTOMATIC_INPUT、FOCUS、RESIZE 与 attach 时的尺寸只算该项归属方的连接；不符的帧丢弃、不关流，CREDIT 照常；非归属方不应答程序的查询。终端只剩非归属方的观看者时保持现有尺寸；最后一条非 observe 的 attach 离开时，归设备的项保持现有尺寸，归本机的恢复 headless 尺寸；因离开而归还、还能再归原设备的项，只有离开的是本机用户的连接时才恢复，否则保持。归属变成本机时（`layout.release`、本机接管，或上述记录消失）若没有任何 attach，不改尺寸，保持到下一条非 observe 的 attach 来过又离开；非归属方请求的尺寸记下，归属变成它时（接管、到期、释放，或布局变化使终端换了项）立即生效，无需重新 attach。后台终端谁都可以输入。
- 声明了设备的连接调用 `terminal.send`、`keys`、`interrupt` 进入别人的项时返回 `not_owner`（上游 schema 的错误列表不变，未列出）；本机连接在有设备归属时以非归属方身份加入，attach 回复带回地址后立即重新检查。本机调用（含 `nhc send` 与程序之间的调用）不检查。
- 声明了设备的连接在 `hello` 里带的 core 身份不算另一台 core 接入（不建 peer 线路）。

### CLI

`nhc open`、`rename`、`close`、`mv`、`show`、`takeover`、`pane split|rm|swap|zoom|rename|mv|out` 都经上面的 RPC，按读到的 `generation` 构造编辑，遇 `conflict` 重读重试最多 3 次；命令成功时的 JSON 是改完的布局（`open --bg` 是终端记录）。

- `<终端>` 先按其中任一 pane 的终端地址找，再按名字（`nhc ls` 的 NAME，或列表里 pane、项的名字）与 id 前缀（至少 4 个字符）找；几个都对得上时报 `ambiguous` 并列出地址；在后台的报 `not_found`，提示用 `show`。pane 同样先按地址，再按名字与 id 前缀。空名字一律报 `usage`。
- `rename <终端> <名字>`：空名字恢复自动名。`mv <终端> [--before <终端>]`：默认移到末尾。
- `close <终端>`：结束该项全部 pane 的程序，人用时先问并写明有几个 pane；带读到的 `generation`，问完之后变了就重读再问。
- `show <终端> [--name N]`：把后台终端放进列表末尾，名字默认取它自己的名字；已在列表里则什么也不做。
- `pane out <pane> [--name N]`：把多个 pane 之一拆成自己的一项，紧跟在原项后面。
- `nhc ls` 的 LIST 列说明每个活终端在哪一项：`#<列表中的位置> <项名> <pane 名>`，没有名字的部分省略，被设备接管时再加 `[device <指纹前 8 位>…]`；后台的写 `background`。JSON 的 `item` 为 `{id, name, place, owner, pane: {id, name, zoomed}}`：`place` 从 1 数，`owner` 是接管它的设备指纹，`null` 为本机用户；后台的为 `null`。行的顺序仍按地址与父子关系，不按列表。core 较旧、暂时读不出列表，或终端正在关闭、刚启动时没有这个字段。
- 旧 core（没有列表，经 `-m` 才会遇到）：以上命令返回 `core_outdated` 并提示怎样更新那台机器，什么也不改、不启动；`ls`、`attach` 等照常。

## core 不管理机器

状态：已实现（2026-12-20），由 `tests/machine_connect.rs` 的 `this_core_keeps_no_machines` 验证。Nearshell 的机器由主机节点服务管理（Mac 上为 App 与 `nearshell-node --mac machine`），各端直连每台机器自己的 core；core 不再经 ssh 镜像、中继别的机器（原 hub）。

- `machine.add`、`machine.connect`、`machine.rename`、`machine.rm` 在 Nearshell 构建（managed 与远端构建）里一律返回 `machines_moved`，提示 `nearshell-node --mac machine` 与 `nhc -m`；方法仍在表里，只为给出这个错误。
- `machine.list` 返回空列表 `{"machines": []}`，不报错：526 的 `nhc -m` 在每个 space、tab、pane 命令前（以及创建之后）都读它来显示终端名，报错会让这些命令失败，创建类命令建好后仍以非零退出。
- `nhc machine`（后面跟什么都一样，命令在 help 中隐藏）不连 core，直接返回同一错误。
- 启动时不读状态目录里的 `machines.json`（旧文件留着不动，从不拨号），所以没有线路、没有机器终端，`events.subscribe` 的快照里没有机器。`terminal.run`/`exec`/`file`/`doc` 的 `on` 只认本 core（其余为 `machine_unknown`）；`nhc` 的 `--on` 与地址前缀经 `-m`（下节）到那台机器自己的 core。
- 默认（上游）构建的机器功能不变。

## 其他机器的 core（`-m`）

状态：已实现，由 `src/cli/route.rs`、`src/machine_link.rs` 的单元测试与 `tests/machine_connect.rs`（两个 scratch core，连接命令为另一个 core 的 `nhc connect --device … --role admin`）验证。日期：2026-12-20。只在 `nearshell` 构建（Unix）里存在。

config 顶层的 `machine_connect = ["<程序>", …, "{machine}"]` 是到达另一台机器 core 的连接命令：一个 argv，`{machine}` 在除程序（argv[0]）以外的各元素内替换为机器名，不经 shell；进程的 stdin/stdout 即那台 core 的 plain 连接（例如主机节点替设备执行的 `nhc connect --device … --role …`）。机器名先按 `check_machine_name` 校验（不合规返回 `invalid_params`，不启动任何进程）。没有配置时 `-m` 返回 `machines_unavailable`，地址前缀按原来的规则交给本机 core。

- `nhc -m <机器> <命令>`（长选项 --machine，可写在命令前后；`run`/`exec` 尾部程序自己的 `-m` 不受影响）在那台机器的 core 上执行命令；`run --on <机器>`、`open|pane split --on <机器>`、`exec`/`file --on <机器>` 与 `-m` 同义。未带 `-m` 时，地址的机器前缀（`box/t7`，前缀须合机器名规则或是 core id；pane 参数只有 `<机器>/<终端 id>` 才算，pane 名字里的 `/` 不算）若不是本机 core 的 id 或名字（读自状态目录 `core.json`），也按同一路径发往那台机器，前缀去掉。
- 一条命令只在一台机器上执行：`-m` 与另一台机器的前缀，或两台机器的前缀，或本机前缀与机器前缀同时出现，返回 `cross_machine`。本机自己的命令（`server` 除 `status`、`update`、`machine`、`connect`、`serve`、`hold`、`build-info`）带 `-m` 返回 `usage`。
- 经 `-m` 时不取当前终端（`HC_TERMINAL_ID`）作默认：需要终端的命令没给地址返回 `address_required`；本机目录不随 `run`、`exec`、`file`、`new`/`split` 发送；`nhc -m box` 不带命令时在那台机器上起它的 shell。
- 每条命令启动一个连接命令进程，命令结束时关闭它的 stdin 并回收（2 秒后强制结束）。非交互命令在连接上先发 `layout.presence {foreground: false}`（见归属：不会把设备拉回前台），`attach` 另起一条前台连接（接入前先在后台连接上查终端由谁占用，见[命令面](#命令面)；连不上时直接报错，不再拨第二次）。
- 输出：人读输出里那台机器的地址带前缀（`box/t7`），可直接用于下一条命令；`--json`（含 `events --json` 的快照与每一行）保持那台 core 的原样输出并加 `"machine": "<机器>"`。CLI 内部前后两次调用之间一律用原样地址，前缀只加在打印出来的内容上。
- 错误：连接命令以非零退出时，stderr 最后一行若是 `{"error":{kind,message,hint}}` 就作为本命令的错误；否则为 `unreachable`，消息 `could not reach <机器> (exit N)`，提示为其 stderr 最后一行。退出码按 kind 映射（不透传连接命令的退出码）：`machine_unknown` 4，命令进行中连接断开（`unavailable`）5，其余到不了的原因 1。连接中途断开为 `unavailable`（`the connection to <机器> ended`），attach 显示 `[connection lost: …; it keeps box/t7 running there: …]` 并恢复终端。不会报告“core 重启”。
- 设备不是终端所在项的归属方时，`send`、`keys`、`interrupt` 返回 `not_owner`，提示那个终端正由别人（那台机器的用户或另一台设备）使用：告诉用户，只在用户要求时 `nhc -m <机器> takeover <终端>`（接管会立即拿走对方的输入权；SKILL.md 同样要求 Agent 不自行接管）；它调用 `layout.takeover`，此后由这台设备输入。不带 `-m` 时由本机用户收回。

## 命令面

状态：已实现（2026-12-22），由 `src/cli/surface.rs`、`src/cli/layout.rs`、`src/platform/systemd.rs` 的单元测试与 `tests/nhc_commands.rs` 验证。

`nhc` 与上游 `hc` 是同一套代码；只有 Nearshell 构建按 `src/cli/surface.rs` 的 `SURFACE` 表决定给人看哪些命令，默认构建的命令、帮助与行为同上游。每条命令必须在表里且只有一行，合并上游带来的新命令或新子命令没有归类时单元测试失败（给已有命令加选项不会提醒）。总帮助是单独的 `src/help_nhc.txt`，测试核对它与表一致，并记着上游 `src/help.txt` 的摘要：合并后摘要变了就失败，先人工比对两份、搬过适用的改动，再更新摘要。

| 类 | 命令 | 行为 |
|---|---|---|
| `Kept` | `run` `ls` `get` `attach` `read` `kill` `rm` `label` `keep` `send` `keys` `interrupt` `wait` `put` `exec` `file` `templates` `server start\|status\|restart` | 同上游（`attach` 的归属提示见下） |
| `Added` | `open` `show` `rename` `mv` `takeover` `pane` | Nearshell 自己的 |
| `Hidden` | `connect` `serve` `hold` `install` `build-info` `schema` `events` | 供程序调用，照常工作，只是不在帮助里 |
| `Refused` | `update`、`machine` | 固定错误码 `managed_distribution`、`machines_moved`，提示写替代做法；不在帮助里 |
| `Confirmed` | `server stop` `close` | 先问人 |

给人看的说法与布局一致：终端是唯一一级列表，每项含一个或多个 pane。

“人”指 stdin 与 stdout 都是终端且没有 `--json`。其余情形（脚本、管道、`--json`）的行为与输出形状不变。

- `nhc open [--name N] [程序…]`：新建终端（列表里新的一项）运行程序（默认 shell）并接入。没有终端可接时返回 `usage`，什么也不启动，提示用 `--bg`。接入失败时程序仍在，错误提示给出地址。
- `nhc open --bg`：同样新建，不接入，打印 `tN started`；非交互或 `--json` 时输出与 `run --bg` 字段相同的精简记录，脚本与 Agent 用它。`name` 是各设备列表里的名字，不要求唯一，也不是 `<t>` 能用的终端名；后续命令用 `address`。
- 不带命令的 `nhc` 列表里的 `new…` 不是命令，不在表里，行为同 `open`：新建终端起 shell 并接入。布局已满（`capacity`）、暂时读不出（`layout_unavailable`）或那台机器的 core 版本对不上（`core_outdated`、`unknown_method`、`client_outdated`）时退回普通终端并说明各设备看不到它。
- `run` 同上游，不进列表，环境也照旧；从列表里的终端启动时并入那一项成为 pane。区别：要能操作并在手机上看到用 `open`，跑完拿结果用 `run`。后台终端照常列在 `nhc` 的列表与 `nhc ls` 里，用 `show` 放进各设备的列表。
- 创建类命令（`open`、`new…`、`pane split`）的 `layout.create` 失败时，CLI 按 pane 标签找到已启动的终端并结束、移除；清理不成则在提示里给出它的地址。core 已不在时不再发请求（那会启动另一个 core），提示用 `nhc ls` 查看。
- 人用 `attach`（或在列表里选一个）接入时，若它由别人占用（本机用户遇到设备接管，或 `-m` 时设备遇到那台机器的用户或另一台设备），先说明谁占着这个终端、输入不会生效，并问是否接管：是则 `layout.takeover` 后接入，否则只观看，Ctrl+D 取消（退出码 130）。`--observe` 与非交互不问。`layout.get` 的 `caller` 是发起连接声明的设备，用来判断是不是自己；经 `-m` 时没有这个字段（旧 core，或连接没有声明设备）就不问。查归属只为这句提示：core 答不出（任何错误码）就不问、照常接入，不归自己的输入仍由 core 丢弃；连不上、连接中断或没有这个终端仍如实报错。问题写到 stderr，stderr 不是终端时接管与停止都不问，照原来执行。名字里的控制字符不打印。
- `server stop` 的问题写明会结束几个终端；答否为 `cancelled`（130），core 不动。

### 登录会话的环境

core 常由 systemd 启动，桌面会话未必把 `DISPLAY` 等交给用户管理器（GNOME、KDE 会，部分窗口管理器不会），由它启动的程序就打不开窗口。人从本机桌面终端用 `open` 或 `new…` 启动程序时，CLI 把自己环境里的登录会话变量作为这次调用的 per-call env 传过去，覆盖 core 自己的值：

- 只传 `src/platform/systemd.rs` 的 `SESSION` 名单（`DISPLAY`、`WAYLAND_DISPLAY`、`XAUTHORITY`、`DBUS_SESSION_BUS_ADDRESS`、`SSH_AUTH_SOCK` 与 `XDG_*` 会话变量），空值、连不上的显示与 SSH agent 去掉；其他变量（含 `PATH`、token）不传。值不写日志。
- 不传的情形：ssh 登录（沿用“ssh 登录的会话变量不进程序”的规则）、在本 core 的终端里运行（变量可能属于更早的登录）、`-m`、`--keep`、脚本与 `--json`。
- 只有 Linux。macOS 的 managed core 拒绝身份以外的 per-call env，且 LaunchAgent 本来就在登录会话里；Windows 的 core 也在登录会话里。
- per-call env 照旧随终端存在状态目录里（只本用户可读）；事后对它用 `nhc keep` 时，恢复的 shell 沿用当时的值。

## Managed program environments (P3)

Only the Cargo features `managed` / `managed-test` enable `[programs]`. Default builds
retain upstream environment behavior. Configure program values in the private
`config.toml`, for example:

```toml
[programs]
unset = ["XDG_CACHE_HOME"]
[programs.env]
XDG_CONFIG_HOME = "/user/config"
XDG_STATE_HOME = "/user/state"
XDG_DATA_HOME = "/user/data"
XDG_RUNTIME_DIR = "/user/runtime"
PATH = "/private/bin:/usr/bin:/bin"
NEARSHELL_HC = "/private/bin/nhc"
```

Run, nested run, replacement shells (keep), and exec use the same merge:
core environment without HC internals, the five XDG homes and terminal identity;
configured program values; per-call identity overrides; configured unset.
Fallback locale and terminal defaults belong to the base, so unset wins over them.
Omit each user XDG value that is unset; core-private XDG never becomes a fallback.
Per-call `env` accepts only TERM, TERM_PROGRAM, TERM_PROGRAM_VERSION and COLORTERM
(including exec); other keys return `managed_program_env`, without echoing values.
Invalid environment entries also fail closed. Managed waited runs do not inject
PAGER/GIT_PAGER/GH_PAGER; configure pager policy in `[programs]` if desired.

After the merge, HC fields from all sources are removed. Run/keep add fresh
terminal identity, socket, scope and PWD; exec adds only its scope and PWD.
Keep re-reads configuration, re-computes terminal identity, and persists only the
per-call override in `restart_env`. Invalid new configuration leaves recovery
pending rather than spawning with private/default environment values.

## Managed lifecycle: launch agent

Managed is a build feature, not a runtime flag that a CLI caller can disable.
Default builds keep upstream auto-start and management behavior. A managed core
has exactly one starter: its launch agent, `<bundle id>.core`, which the App
bundle carries (`Contents/Library/LaunchAgents/<bundle id>.core.plist`) and
registers. There is no owner capability: any process of the same user may start,
stop or restart the core, as with upstream.

- **Agent.** The plist runs the bundle's `Contents/Resources/HerdrCore/nhc`
  (`BundleProgram`) as `serve --launchd` with `RunAtLoad`, `KeepAlive {SuccessfulExit:
  false}`, `ProcessType Interactive`, `AbandonProcessGroup`, `Umask 18`,
  `ExitTimeOut 60` and standard streams on `/dev/null`.
- **Step over.** `serve --launchd` accepts only a child of launchd whose
  `XPC_SERVICE_NAME` is the agent's label. Before any thread it resolves the
  compiled root and `exec`s `<root>/bin/nhc serve --launchd --via <bundle nhc>`
  (same pid) with launchd's environment minus `HC_*`, `XDG_*`, `XPC_FLAGS` and
  terminal identity, the two private XDG roots, `HC_RUNTIME=1` and, when the
  config's `[programs.env]` has one, its `PATH` (the App writes the login PATH
  there; launchd's is minimal, and machine dialing runs `--via` commands and
  ssh proxies with the core's PATH; a config that cannot be read keeps
  launchd's PATH and says so in core.log); its stderr goes to
  `state/.../core.log`. Before the step over, `<root>/bin` must be a directory
  and `nhc` in it a plain file (neither a link), and, unless the bundle's nhc is
  ad-hoc signed, the installed copy must satisfy `identifier "<the bundle nhc's
  identifier>" and anchor apple generic and certificate leaf[subject.OU] =
  "<its team>"`; a signed bundle nhc whose Team ID or identifier cannot be read
  (or is malformed) fails closed. These are path checks: another process of
  the same user could swap the file between the check and the exec (it could
  equally replace the bundle). The installed copy checks it is
  `<root>/bin/nhc` and that `XPC_SERVICE_NAME` (passed on by the step over) is
  the agent's label, then sets it to `0` for everything it starts, so the core
  and every holder run the copy the App installed. `server.status` reports `launchd: {label, via}` (null for a
  core started otherwise).
- **Refusals.** A product `serve` that is not `serve --launchd`, or is from anything
  but launchd, returns `managed_launch` before resolving any path. A
  launchd-started core exits 0 after an explicit `server.stop`, when another
  core already answers at its socket, and on a permanent failure its log
  explains (launch environment, an installed core that is missing, a link,
  not signed by this build's team or cannot run), so the agent stays down. A
  config the PATH step cannot read only logs a line and keeps launchd's PATH.
  It exits non-zero, and launchd starts it again after its throttle
  interval, on: 70 SIGTERM handover (a quit, a kill, `kickstart -k`; bootout and
  logout remove the job instead), 71 core.lock still held after 2 s with no core
  answering (a probe), and, before its log is open (in either stage), 72 no
  agent label, 73 no usable paths (no private root, an `HC_SOCKET` or
  `HC_SESSION` override, or the config missing, unparsable or naming an unsafe
  socket directory; the App writes the config when it launches and
  reconciles, so a broken one is retried until then), 74 no state directory,
  75 launchd named another agent.
  `launchctl print` shows the last code. The
  `server.restart` RPC returns `managed_launch` in product builds (a restart is
  the agent's).
- **Local only.** `server.stop` and `server.restart` return `local_only` on a
  connection that declared a device (`connection.declare`) and on a peer
  machine's core that dialed in. This guards against accidents, not against
  a device: one allowed `terminal.run` can run `nhc server stop` here.
- **Lifecycle commands.** Any managed `nhc` command finding no core asks
  launchd to start the agent (`launchctl kickstart gui/<uid>/<label>`), so a
  stopped core stays down only until the next CLI call (or the App's
  recovery); if launchd has no such job (launchctl's status 113),
  `agent_not_registered`; any other launchctl failure is `unavailable`. `server start` does the same and returns the status.
  `server restart` is `kickstart -k`: SIGTERM is the core's planned handover,
  so holders keep every PTY and screen; it returns the new core's status.
  `server stop` is the `server.stop` RPC with the completion barrier below; the
  core exits 0 and stays down until the next start. A restart counts the core
  as restarted once its pid differs or, when the old pid could not be read,
  once its uptime is shorter than the wait. `update` returns
  `managed_distribution`: the App replaces `<root>/bin/nhc` and restarts.
  Holders never start a core.
- **Handover time.** On SIGTERM all holders share one 6 s goodbye deadline (plus
  at most two 6 s sweep waits), well inside `ExitTimeOut`.
- **Peers.** The core and holder sockets accept only connections from the same
  user (`getpeereid`), besides the private socket directory.
- **Old configs.** A config's `owner_token_sha256` from an older App is ignored.
- **Test builds.** `nearshell-test` builds (`managed-test`) may also run `serve`
  directly. Without an agent label a test core starts only on an explicit
  `server start`/`server restart` (through a one-shot launchd job that leaves the
  starter's coalition, as before); ordinary commands then return
  `agent_not_registered`. A test may give its core an agent with
  `NEARSHELL_HC_TEST_LAUNCHD_LABEL=<bundle id>.core.<suffix>` in the agent's and
  the CLI's environment; the lifecycle commands then go through launchd as in a
  product build.

Managed CLI stop prepares its read timeout before sending the request:
on macOS, setting SO_RCVTIMEO after the peer closes can return EINVAL even for a
clean EOF. A successful response acknowledges the operation; it does not alone
prove service departure. The CLI then observes EOF and acquires the existing
`state/herdr-core/default/core.lock` inode, opened before the request. With no
reachable listener, `stopped:false` is
returned only if core.lock is absent or available; an unreachable service still
holding the lock is unconfirmed, not evidence of completed departure.
The request/response read and the completion wait
are each bounded by 30 seconds; waiting for completion never resends the request.

- `managed_shutdown_unconfirmed` means preparation failed or no successful
  acknowledgement was confirmed. The effect can be unknown; inspect state first.
- `managed_shutdown_incomplete` means acknowledgement was received but the pinned
  service lock was not released within the completion deadline. Keep the managed
  files; a disconnected client socket is not a cleanup barrier.
- `managed_shutdown_transport` means acknowledgement and service-lock release
  were both observed, but the transport ended abnormally (or sent extra bytes).
  This is a completed service departure with a transport error; do not resend
  shutdown.

These completion codes are CLI observations; direct RPC still acknowledges the
server operation and its caller must enforce the departure barrier itself.

The launch environment strips all inherited HC_* and XDG_* plus terminal
identity, then sets only the private XDG_CONFIG_HOME/XDG_STATE_HOME (and
HC_RUNTIME). Other launcher values form the program base. Programs receive
their user XDG via P3. Hidden `serve` refuses any other environment
(`managed_launch`).

**替换受管副本后必须重启才能新建终端。** 受管路径统一为
`<root>/bin/nhc`。即使 R 与 B 的 P8 身份和 hash 完全相同，只要 D 不同或损坏，
也必须先原子复制可信 B 为 D，再计划内重启（launch agent 的 `kickstart -k`）；待确认新 core 身份后才能
继续新建终端。已有 PTY 由 holder 保留，不修改 holder 的构建身份校验。
不要把“旧终端仍存活”视为新 core/holder 已可接收新任务。

Run `just managed-check` on macOS with the same Zig as `just check`. It freezes a
default-build hc in scratch before compiling managed-test; the cross-distribution
test starts that hc with a second scratch XDG/config/socket set. It never touches
the installed hc or the default user session. Ordinary `cargo test --features
managed-test --lib --test managed` skips only that fixture-dependent test and the
existing upstream namespace helper. Do not distribute managed-test builds.


## P1 ordered paint contract

`hello.features` advertises `paint-marks`; API callers enable it with
`terminal.attach {marks:true}`. The complete MARK payload, ordering, CREDIT,
resync and resource contracts are in [the wire specification](../schema/README.md#ordered-paint-marks-fork-extension).
This applies to both default and managed builds. CLI attach remains unmarked.
No holder protocol or vendored Ghostty source changes are needed.

The default shared pending limit is 64 MiB (`viewer_pending_bytes` in config,
server restart to apply). A 4,600-row per-cell RGB history produced more than
4 MiB of VT paint with a measured shared-budget peak around 23 MiB for two
viewers and interrupted repaint. Twenty-four paused readers hit the 64 MiB cap;
allocations stayed within it and all reservations were released on disconnect.
Budget exhaustion may close affected streams (`paint_limit`); it does not kill
the terminal or lift the cap. Product workload tuning belongs to the later
CoreHost integration gates.

## P2 palette and dark preference

`hello.features` includes `display-palette`. Display accepts a sparse 0–255
palette and an explicit dark/light preference. The [wire contract](../schema/README.md#display-colors-display-palette-fork-feature)
defines replacement/omission, validation, query ownership, and the required
`paint_begin.colors` default layer. Both default and managed builds implement
this opt-in color replay contract.

The pinned Ghostty FFI already exposes default/effective colors and preserves
OSC overrides when defaults change. No vendor source or submodule revision
change is needed. Frozen replay clones recover override bits by temporarily
changing defaults to different colors and restoring them before formatting;
this handles overrides equal to defaults without depending on snapshot binary
layout. Canonical terminals are never probed this way. Snapshot restoration
retains saved color defaults; explicit dark is a viewer fact and must be sent
again after reconnect, while program colors survive handover.

## Marked paint history

For `terminal.attach` with `marks: true`, `history: N` is a subscription bound,
not only an initial-paint option. Every later synthetic paint (resize, display
facts, overflow, stitch or holder restoration) replays up to the same N history
rows; a machine relay attaches there again with the same N when its line comes
back. Receivers replace their parser at `paint_begin`, so a screen-only resync
would otherwise silently erase scrollback. As in upstream v0.1.21, attaching
on an alternate screen also restores the hidden primary screen and its bounded
history, so leaving the alternate screen reveals the original primary content.
CREDIT and shared pending budgets still apply to the
entire replay. Unmarked viewers keep upstream behavior.

## Agent naming

Nearshell builds (`nearshell`) name the coding agent running in a terminal's
foreground group and advertise the hello feature `agents`. The terminal
record's `foreground` gains two optional fields, both present or both absent:

- `agent`: the catalog key (`crates/herdr-core/src/agents.rs`, `CATALOG`) of
  the first process of the foreground group, owned by the core's user, whose
  name, executable path or script (for `node`, `bun`, `deno` and `python*`,
  the first non-flag argument) the catalog names. The walk starts at the
  group leader and reads at most 64 processes.
- `instance`: `<pid>@<start>`, that process's id and start time (macOS:
  microseconds since the epoch; Linux: clock ticks since boot). An exec keeps
  the instance, so an exec into another agent changes only `agent`.

A shell at its prompt, a stopped terminal and a group with no agent have
neither. Status still comes only from OSC 7501; naming never changes it.

A holder that has not answered a sample within its second has said nothing:
the terminal keeps its `foreground`, agent included, and an answer that comes
later is taken at the next sample instead of asking again. Only after ten
seconds without an answer does the terminal have no `foreground` (a holder
that is gone is another matter: its terminals are lost at once). The core
logs `core: foreground_unanswered rounds=<n> terminals=<most in one sample>
stale=<samples dropped>` at the first missing answer, when a sample is
dropped, and otherwise at most once a minute: counts only. A holder the core
is reconnecting to after its reading of it failed (up to five seconds) has
said nothing either: its terminals keep their `foreground` the same way,
under the same ten seconds, until it is back or given up on. A terminal with
no holder to ask (a kept one waiting to start again, or one whose holder was
given up on) is not one of these: it has no `foreground` and is not counted.
An answer is about the program the
terminal ran when its holder was asked; once that program ended, an answer
that comes late is dropped with what was still waited for.

The sampler answers from each terminal's last walk while nothing in the group
changed; the walks it cannot answer run on a blocking thread, never on the
core's event loop, which also writes every client's output. A group new in
front is walked the next sample if it is still there, so a build's short
jobs are not walked at all and an agent is named one sample after it came to
the front. macOS watches the walked processes with one kqueue
(`EVFILT_PROC`) read by one blocked thread: the agent's exec or exit, or the
leader's exec, walks again at the next sample; other members' forks and
execs after four samples; their exits never. Without that thread or a watch,
a kept walk is trusted for four samples. Linux keeps a found agent's
`/proc/<pid>/stat` open and re-reads it each sample; a group with no agent
is walked again after four samples (children from
`/proc/<pid>/task/<tid>/children`, else a `/proc` scan at most every 5 s).
Argument words are read up to 8, from at most 256 KiB (macOS) or 16 KiB
(Linux), the environment never. `tests/agents.rs` covers wrappers, script
runtimes, exec, an agent ending under its wrapper and the prompt on both
(managed-test on macOS, `check-remote.sh` on Linux).

Windows has no process groups: what is in front is the newest live child of
the terminal's shell (console hosts aside), else the shell. Names and script
paths are split at `\` and `/` alike, mixed or doubled as npm's shims write
them. npm installs an agent as a package that `node.exe` runs (behind a cmd
or a pwsh shim, which start node themselves): when the script's own name is
not in the catalog, the package after its last `node_modules`
(`@anthropic-ai/claude-code`, `@openai/codex`, any case) names the agent. A
node launcher that starts a native program (Codex) stays in front and is
named by its script. A walk's child must have started after its parent (a
reused pid is another process's), and reads at most 64 processes.
`instance`'s start is the creation time (100 ns since 1601). These rules
follow programs written to behave like npm's shims and launchers on
Windows CI (`tests/agents.rs`); they are not checked against real Claude
Code or Codex.

Reading what runs on Windows takes a snapshot of every process on the
machine, so a sample takes one at most, shared by its terminals, and idle
terminals ask for one rarely. With each sample the holder sends a number
standing for the processes in the terminal's job (`members`) and whether its
first program is alone there. A shell alone is at its prompt and is not
walked, so what it started outside its job (an elevated program in a window of
its own) no longer counts as running in the terminal. A status still kept
then is one a program that left did not clear, and is cleared, as it is
elsewhere when the shell is back in front; a shell in front with anything
else in its job clears nothing. Elsewhere a walk that
found no agent is done again within four samples (2 s) once `members` changed
or the terminal printed something. While neither happens only a silent program
that left the job can be new, and the walk is done again after as long as the
job has been unchanged, at most 32 samples (16 s), on the same samples in
every terminal. A holder of an older core does not send `members`, and one
that could not read all of a job's processes says so: these terminals are
walked every fourth sample, all on the same one. What a sample reads of
processes it already knows is kept: the holder opens only those new in a job,
the core only a program new in front, and both keep them open while they stay
(their pids are then not reused).

On every platform a sample asks all holders at once, and all have one second
together to answer: a stuck holder delays a sample by that second, however many
terminals it has.

## Projects

Nearshell builds say which project a terminal works in and advertise the
hello feature `project`. The terminal record gains an optional `project`:

```json
{"root": "/Users/me/src/app", "branch": "main"}
{"root": "/Users/me/src/app", "commit": "89abcdef", "worktree": "/Users/me/src/app-fix"}
```

- `root`: the working tree of the Git repository the terminal's folder is
  in. In a linked worktree it is the repository's main working tree, so every
  worktree of one repository names the same root. A worktree of a bare
  repository, a worktree whose main tree is the home folder or the top of a
  drive, and a submodule name their own.
- `branch`: the branch `HEAD` names. Absent when HEAD is detached, and when
  it names nothing the core takes: not `ref: refs/heads/<name>`, or a name
  Git would refuse, longer than 255 bytes or with control or format
  characters (so also a reftable repository, whose `HEAD` is a placeholder).
- `commit`: only for a detached HEAD, the first eight digits of its commit.
- `worktree`: only in a linked worktree, that worktree's own root.

It is absent in no repository. A folder is known once a look at it was
finished; until then (the first look is out, failed or was not reached)
nothing is known of it, which is not "in no repository", and nothing is told.
A terminal in a folder not yet known keeps the `project` it had if that
folder is, by its name, in the working tree the project was found for
(`worktree` if it has one, else `root`; without regard to case on Windows),
and has none if the folder is elsewhere: after a change of folder it shows no
project for a moment (a sample, or as long as no look of the new folder can
be finished) rather than the project of the folder it left. A repository,
submodule or worktree inside that tree cannot be told by name from a folder
of the tree, so a terminal that enters one shows the project around it until
the inner folder is looked at (a sample, as a rule): clearing there would
blank the project at every new folder of one repository. Neither lasts: a
folder no look could be finished at for 30 s after the first try counts as
in no project, and its terminals show `null`, until a look is finished.
Inside the tree, then, `null` comes of a finished look that gave no project
(no repository, or one of the places below that are not looked at) and of
those 30 s. A name with `..` in it is never taken to be inside. The folder
is where the terminal's program works (`foreground.cwd`), else where it last
did, else the record's `cwd`. Each terminal has its own, so each pane of a
list entry has: a client picks one for the entry as it picks the entry's
folder. A finished terminal keeps the project it had. A change is the event
`{"type": "project", "terminal": "t3", "data": {"project": {…}}}`, with
`null` when it left every repository; the record in snapshots and lists
carries it too.

How it is read (`crates/herdr-core/src/project.rs`, `project/look.rs`):

- No program is run. From the folder, links followed as the system follows
  them, the look goes up one folder at a time for a `.git`, and stops before
  the user's home folder and before the top of the file system or drive:
  neither is a project, and from below home nothing at or above it is looked
  at.
- A `.git` folder is the repository's folder. A `.git` file is read if it is
  a regular file of at most 4096 bytes holding the one line `gitdir: <path>`
  (from the folder it is in); that path, if it is a folder, is the
  repository's folder. A `.git` that is a symbolic link is not followed. A
  marker that says nothing usable is passed over and the look goes on up.
- In the repository's folder only `HEAD` and `commondir` are read, each only
  if it is a regular file of at most 4096 bytes: a link there is never read
  through, a pipe never waited for. The file is checked, opened without
  blocking, and checked again by size and time once open. On Unix it is
  opened with `O_NOFOLLOW`, so a link put there between the check and the
  open is refused whatever it leads to; on Windows the check after opening is
  all there is, and such a link to a file of the same size and time would be
  read (its content still has to pass as a marker). `commondir` (one
  line, from the repository's folder) names the repository a linked worktree
  belongs to; when that folder is named `.git`, `root` is the folder it is in.
- What the files say is untrusted: it must be UTF-8, one line and of the
  shapes above, and nothing of it reaches the record but a branch name that
  passed, eight hex digits, and the names of folders that exist.
- Not looked at, so never in a project: folders where a look may mount a
  drive, ask another machine or meet a device (`/net` and `/dev`; on macOS
  also `/network`, `/home` and `/.vol`; on Linux `/proc` and `/sys`; on
  Windows UNC paths, device paths and drive letters given to another
  machine's share), whether the terminal is there or a `.git` file or
  `commondir` points there. Other network mounts are looked at, under the
  guard below. A share or a device is refused by its name alone, before the
  folder's long name is asked for (Windows, for a name with `~`).
  Windows drive paths work, with either slash in a `.git` file. A worktree's
  `root` is spelled as its `.git` file spells the repository, so compare the
  roots of a Windows machine without regard to case.
- Not read either: what the system would have to fetch, as the file calls
  tell it with `offline` (`platform::is_offline`: a dataless file or folder
  on macOS, as iCloud Drive leaves them; the offline and recall attributes on
  Windows). When the terminal's folder, a `.git`, the folder a `.git` file or
  `commondir` names, or `commondir` is such, the look ends there, finished,
  and the folder is in no project until it is on the disk again (seen at the
  next whole look). A `HEAD` that is such is as one that cannot be read: the
  project is known without it and is told with `root` and no `branch`. The
  folders above the terminal's are not checked for it.

Cost and timing:

- Looks run on at most two threads of their own, as the file calls do
  (`files/disk.rs`), never on the foreground sampler or the event loop. The
  sampler applies what is known and starts what is due, so a project shows
  one sample after its folder (0.5 to 1 s). Every system call passes the
  guard the file calls share: a path that held a call for 500 ms fails later
  calls at or below it at once. A round's looks have 3 s together. One that
  failed is tried again after 10 s, one that was not reached in the next
  round, and neither changes what is known of its folder: a project found
  before stands, and a folder never looked at to the end stays unknown, for
  30 s at most (see above for what its terminals show).
- For each distinct folder a live terminal is in: one `lstat` of its `HEAD`
  every 2 s (a branch change shows within about 3 s; one that left the
  file's size and time as they were, at the next whole look), and a whole
  look every 30 s (an `lstat` for each part of the folder's path and each
  folder up to the repository, and the reads above), so a repository made or
  removed under a terminal shows within 30 s. A folder is forgotten 60 s
  after its last live terminal left it; at most 1024 are kept.
- Log: `core: project_looks_failed count=<n>`, at most once a minute. No
  path, branch or commit is ever logged.

macOS privacy, not checked on a device: the core has no rule for the folders
macOS asks consent for (Desktop, Documents, Downloads and the like), in looks
or in the file calls. For a terminal in such a folder a look calls `lstat`
on each part of the folder's path (and of a path a `.git` file or
`commondir` names) and on `.git` there and in each folder up to home, and
opens files (a `.git` file, `HEAD`, `commondir`) only where it found a
`.git`. So in a repository
there, a look reads files without anyone having asked, and the system's
request may come up for it before anything the user did in that terminal;
whether `lstat` alone brings it up is not known. A refusal reads as the
marker not being there.

A client that reads `project`: check the hello feature; keep `project` from
the record and take the `project` event (it carries no record, so a client
that only keeps whitelisted record fields must add both); group by machine
and `root`, and show `branch`, `commit` or `worktree` on the row.
`tests/foreground.rs` runs it against a real core, `src/project/tests.rs` on
folders of every shape above.

## Git changes

Nearshell builds advertise the hello feature `git` and answer two calls that
only read, for a client that shows a machine's files. They run that machine's
own git with its user's rights, act on the core's own machine (no `on`), and
are refused to a watch-only connection. Errors never name a path or repeat
what git said.

- `git.status {path | path_raw, cwd?, against?}`: `path` is any folder in the
  working tree, given as for `file.list`. The answer has the tree's `root`,
  where in it that `folder` is (links followed, so a client need not compare
  paths), its `branch` (or a detached HEAD's `commit`), and `changes` by path: what
  differs from the last commit, staged and unstaged together, and untracked
  files that are not ignored. A `path` in it is from `root`, with `/` on every
  system. At most 2,000 are given, tracked ones first; `total` counts all git
  told (up to 8 MiB of it) and `truncated` says that some are missing. Without `root` the folder is in
  no working tree. As for a terminal's `project`, a repository in the user's
  home folder itself or on a share is none.
- `git.diff {path | path_raw, cwd?, file, from?, against?}`: one file's patch,
  as `git diff` prints it, at most 512 KiB of whole lines (`truncated`).
  `binary` files have no lines. An untracked file has an empty patch: read
  the file itself.

`against: "branch"` compares with where HEAD left the main branch instead, so
what was committed since counts too. The main branch is what `origin/HEAD`
says, else `origin/main`, `origin/master`, `main` or `master`; `base` names
it. With none of them, or nothing in common, the call fails with `no_base`.

Nothing is written: not the index either, so no other git finds it locked. A
file system monitor, an external diff, a text converter, a pager and hooks
that a repository names are not started, and nothing is fetched. A content
filter (`filter.*.clean`, `filter.*.process`, as Git LFS has) does run where
git needs it to compare a file, as in any `git status`. A `.git` that is no
repository, and one whose settings name another working tree
(`core.worktree`), fail with `git_failed`.

Two calls run at once and others wait 2 s (`busy`). A run of git gets 10 s
(`timed_out`). A call ends with its connection, or by `$/cancelRequest`.

On macOS `/usr/bin/git` is never started: with no developer tools installed it
would ask whoever is at the screen to install them. Git is taken from the
other folders of `PATH`, then from the developer tools; with none the call
fails with `git_missing`.

A client treats every error as "no marks" and shows the files all the same.

## Agent notifications

Nearshell builds keep agent notifications and advertise the hello feature
`notify`. One task (`crates/herdr-core/src/notify/`) reads the core's own
terminal events (`status`, `foreground`, `title`, `created`, `restarted`,
`finished`, `lost`, `removed`) from a bounded queue; if it falls behind it
reads every terminal again. Output alone never reaches it, and the viewers'
path does not call it. Each terminal with an agent in front has an activity:

- `target`: base64 of SHA-256 over `NEARSHELL-CORE-NOTIFICATION-TARGET-V1\0`,
  the core id, the address and `created_ms` (each followed by `\0`), the
  App's digest for the same terminal; it is also the mute scope.
- `terminal`, `agent`, `instance` (from `foreground`), `title` (the
  terminal's title without a leading Braille spinner run U+2800–U+28FF and
  the whitespace after it, as the App strips it; else the agent key) and `project` (the last folder of the
  foreground's working directory, else of the record's `cwd`), at most 128
  bytes, no control or format characters.
- `status`: the state of the program's active OSC 7501 record, which is the
  root record, or a blocked record while there is no root (so `blocked`, as
  the core itself reads it); `unknown` when it never reported, after a
  reset, or when that record's `app` names another agent.

Changes become records the way the App's reducer and journal made them:
`needsInput` (blocked or error; then `resolved`, `ended` or `unknown`) and
`turnEnded` (`completed`, after working or blocked), at most 1000, closed
ones for 30 days. A record becomes `alert_ready` once its state held for a
second, unless it is read, muted or from the first look. A request whose
agent went out of sight is `ended`; when the same process is next seen and
is still blocked, and its program reported nothing in between, that record
is `pending` again under its id instead of a new one, and becomes
`alert_ready` only if it never was (a record that was ready in the file a
restarted core read counts as having been). Once the program reported while
its agent was out of sight (it was answered and may be waiting again), or
the notifier fell behind and could have missed that, or more than 64
requests went out of sight since, the request seen next is a new record
that alerts on its own.

Clients must therefore not treat `ended` as final for a `needsInput`
record: the same id can come back as `pending`, with a higher `revision`
and with `alert_ready` false (it turns true later only if the record never
was ready). A record back at `pending` is a request still waiting, and a
client must show it as unhandled. Only the record's own `read`, which keeps
what `notify.apply` gave it, says it was read; a client must not mark a
record read, with `notify.apply` or in what it keeps of its own, because it
saw the record `ended`, and must drop any such mark of its own when the
record returns to `pending`.

Records, reads and
mutes are written to `<state>/notifications.json` (0600, atomic, outside
every lock, at most once a second, never for activity alone). An update
that changes nothing records depend on (a title, with the same statuses and
waiting requests) takes no pass over the records. A clean stop freezes the
records and marks the file clean, so nothing a client saw is missing from
it; any other start gives the records a new `epoch`, and an unreadable file
is set aside as `notifications.json.invalid`.

- `notify.read {after?: {epoch, revision}, limit?, policy?: {epoch, revision}}`
  pages records by revision (at most 64 a page). `reset` when `after` is
  absent, of another epoch, older than what removals are remembered for, or
  ahead of the core. The last page (`more` false) carries every activity and,
  unless the reader's `policy` is the current one, the mute policy.
- `notify.apply {reads?, mute?, expect_policy?}` marks records read by event
  id (idempotent; unknown ids ignored) and changes mutes, all or none, only
  if the policy is still `expect_policy` (`rejection: "conflict"` otherwise,
  `scope_limit` past 4096 scopes); it answers once the file holds the change
  (`unavailable` if it cannot be saved, or once the core is stopping).
- `notify.subscribe` (framed; one a connection, `capacity` past that) opens
  a channel of `notify` lines `{epoch, revision, activity, list}`: the latest
  only, sent once the channel's queue is empty (its writer tells the notifier
  when it empties; nothing polls). Records, reads and mutes are told at once;
  a change of activity or of `list` alone at most once a second, and a change
  of title alone (which no transition comes of) goes into the activities only
  then.

`connection.declare {device, role, watch: true}` (`nhc connect --watch`)
makes a watch connection: it may call only the methods in the table below;
anything else is refused before routing with `watch_only` (logged at most
once a minute, with a count), and frames on its channels other than credit
and close are dropped. It takes no owner seat, so nothing it calls counts as
its device being here: reading leaves who owns each item, and how long a
device has been away, as they were. A device has at most one: a newer watch
connection ends the older.

| A watch connection may call | It gets |
| --- | --- |
| `hello` | what any connection gets |
| `notify.read` | notification records, every agent's activity, the mute policy |
| `notify.apply` | its reads and mutes taken; the policy |
| `notify.subscribe` | `channel`, `epoch`, `revision`, `activity`, `list`, then the `notify` lines |
| `layout.get {items: true}` | `version`; `items` (each `id`, `name`, `automaticName`, `colorIndex`, `generation`, `zoom`, `wasSpace` and its tree of panes: `id`, `terminal` `{coreID, address, createdMs}`, `axis`, `children`, `weights`, `adoption`, `displayName`); `background` (identities); `owners` (item id to device); `caller` |
| `layout.get {items: true, terminals: true}` | the same, and `list` and `terminals`: for each terminal here `address`, `created_ms`, `state`, `name`, `labels` (`nearshell.displayName` alone), `cwd`, `foreground` (`cwd` alone), `project` |

The table is the whole list (`WATCH_METHODS` in `src/api/connection.rs`);
every other name is refused, known or not: `terminal.list`, `terminal.get`
and `events.subscribe` (also for layout events alone), everything that reads
or types into a terminal, starts, ends or labels one, `file.*`, `doc.*`,
`machine.*`, every other `layout.*`, `server.*`, `templates.list`,
`rpc.discover`, `connection.declare`. `layout.get` is answered here and never
sent on to another machine. An entry of `terminals` is built field by field
(`src/api/listed.rs`), under the names the record has, so a fact added to the
record later is not in it: no `argv`, title, status, size, pid, exit code,
other label, nor the foreground program's name, arguments or agent (agents
come with `notify.read`). Any connection may ask for `terminals` (hello
feature `watch-list`); without it the answer is what it was.

`list` counts the changes of what `layout.get` gives with `terminals`: a new
layout version, a terminal created, restarted, lost, finished or removed, its
labels, its foreground folder, its project. It starts at 0 with each core
(so a client reads once on every new connection, whatever the count) and
may move without a visible difference. `layout.get` gives the count its
answer is at (read under the lock those changes are made under), so a client
reads again when a `notify` line's `list` differs from its last answer's.
A client that takes `notify` lines must compare `list` apart from the rest:
a line where only `list` moved asks for `layout.get`, not for `notify.read`.
Such lines are part of the stream as it is meant to be, one a second at most
while the list keeps changing (a terminal going from folder to folder); for
a line where only `list` changed a client may compare `list` alone.

Log lines are
`core: notify event=<code>` with counts and fixed codes only; if the
notifier ever stops, `event=notifier_ended reason=<panic|returned|cancelled>`.
`tests/notify.rs` covers reading, reading again, restarts, mutes, the
subscription and watch connections (managed-test on macOS, `check-remote.sh`
on Linux); `src/server/watch_tests.rs` asks every method as a watch
connection, and checks what `terminals` holds, that reading moves no owner
or time away, and what moves `list`; `src/notify/testdata/sequences.json` is shared with the App's
comparison test.

## nhc 命令与环境

managed命令为nhc，不提供旧名或hc别名；NEARSHELL_HC仍是绝对命令入口。App负责在programs.env里前置私有bin并写入NEARSHELL_HC。run/exec/keep均重新读取config，新程序采用新环境，已有PTY进程不受追溯修改。改名时App先验签安装nhc、按计划内restart保留旧PTY，再删除其私有bin旧入口。

Nearshell 构建的 core 不拨号别的机器（见[core 不管理机器](#core-不管理机器)）；默认构建的安装与远端行为保持上游。
