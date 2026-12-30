# Clash NodePilot

NodePilot 用本机 Mihomo 内核测试 Clash 节点，按延迟、下载、上传、服务检测和出口 IP 信息筛选，生成 YAML 或临时本机订阅。Windows 发行包提供两个程序，桌面版和命令行版共享测速、筛选及导出逻辑。

## 第一次使用

1. 双击 `clash-nodepilot.exe`。右上角显示内核状态，可以点开手动选取 `verge-mihomo.exe` 或 `mihomo.exe`。程序优先尝试指定路径，随后自动查找。发行包不含内核。
2. 选择本地配置文件，或粘贴 HTTP(S) 订阅、YAML、URI 列表及其 Base64 文本。支持常见的 SS、VMess、VLESS、Trojan、Hysteria2、TUIC 链接。单份输入最多 32 MiB。YAML 可用顶层节点数组或 `proxies`。
3. 初次建议点「测速设置」，限制节点数量及总流量。标准模式默认单节点串行下载，每节点 2 条连接，单次 4 秒，每节点最多 50 MiB。**总预算默认不限**。极速模式为 2 节点并发、每节点 2 条连接、单次 2 秒，延迟超过 1,500 ms 时跳过下载。切换模式保留附加检测选项。
4. 开始后可随时停止。顶部显示本次预设、延迟轮次、下载时长、连接数和并发节点数。测速中或完成后点「本次参数」，可查看启动时生效的超时、预算、早停、上传、服务和 IP 检测等设置。修改下一次任务不会改变本次记录。点表头排序，点「详情」查看抖动、失败率、传输量、服务响应和跳过原因。窄窗口会隐藏部分次要列。
5. 每行都能勾选。「勾选当前列表」追加当前分类和搜索结果，「仅选可导出项」将选择替换为当前列表中符合导出条件的节点。勾选后自动开启「仅勾选项」，点「清空勾选」会同时关闭它。分类、搜索及导出条件仍然生效。勾选数与可导出数不同时，可将鼠标停在复选框上查看原因。无效的导出条件会阻止导出。
6. 打开「预览并导出」查看最终名称。可调整策略组、规则、重命名和保存路径，或直接启动本机订阅。两种方式使用同一份预览结果，默认均执行结构检查及 `mihomo -t`。导出会替换指定文件，建议首次另存。关闭订阅、开始新测速或退出程序会停止旧服务。

**从旧版升级**　桌面版不再默认限制导出延迟。首次加载旧偏好时，程序会清除原来的 800 ms 上限，保留其他值。旧版无法区分默认值与手动填写的 800 ms，如需此上限，请在「导出条件」重新填写。测速设置中的高延迟阈值控制是否下载，与导出上限分开设置。

## 怎样理解结果

| 指标 | 计算与限制 |
|---|---|
| 下载成功 | 延迟可达且取得正的有效下载样本。默认只导出这一类。可选的上传失败不会抹掉下载成绩 |
| 仅延迟 | 延迟成功，但因延迟阈值、早停或预算跳过下载。需显式允许导出，最低下载速度大于零时仍会被排除 |
| 探测失败率 | HTTP 延迟探测失败轮次的比例，不能等同于链路丢包率 |
| 下载、上传 | 表中使用 MiB/s，1 MiB 为 1,048,576 字节。多条下载流共享时间窗。上传按交给 HTTP 传输层的正文统计，不表示服务器已确认接收 |
| 流量预算 | 所有节点的下载和上传正文共享预算。回退、断流、取消时已使用的正文计入消耗。进度在传输结算后更新。不包含拉取订阅、延迟及附加检测、协议开销或在途流量，运营商计量可能更高 |
| 达标早停 | 达到指定数量后停止发起新的下载，已开始的任务可继续。早停门槛与导出的最低下载速度分别设置 |
| 服务检测 | 仅下载成功后运行。结果是当前探测条件下的判断，不能保证账号权限、实际播放或地区长期可用。页面或接口可达单独显示，未确认、受限、需验证和超时分别记录 |
| 出口 IP | 测速前勾选「出口 IP 检测」。仅对下载成功的节点查询。点击表中地址可复制，详情中可以查看备用查询或失败原因。只有机房、代理、VPN 三项都明确为否时，才通过排除机房的筛选 |

## 出口 IP 查询

默认通过当前被测节点请求 ipapi.is。主接口超时、限流或未返回有效地址时，在剩余超时时间内通过同一节点请求 ipify。支持 IPv4、IPv6、纯地址文本和含有 `ip` 字段的 JSON。Google 验证提示单独探测，不决定地址是否显示。风险字段未知时不会当作无风险，ASN 国家相同也不能证明原生或住宅属性。

可在 `unlock_probes.toml` 顶层填写 `ip_fallback_url = ""` 关闭备用查询，或将值设为自己的备用接口地址。指定不同的 `ip_quality_url` 后，只有显式设置备用地址才会重试。新的配置在下次测速时生效。

## PowerShell 用法

在发行包目录执行。请先将命令里的配置路径替换为自己的文件路径。使用命令行参数传入订阅可能被本机进程列表或终端历史记录保存。

```powershell
.\clash-nodepilot-cli.exe test --help
.\clash-nodepilot-cli.exe test -s ".\节点订阅.yaml" --limit 10 --dedup --traffic-cap-mb 100 --max-download-mb 20 --early-stop 3 --early-stop-speed 5 --min-download 5 --rename -o ".\out.yaml"
.\clash-nodepilot-cli.exe validate ".\out.yaml"
```

手动指定内核时，将 `--core` 放在子命令前，也可设置环境变量 `NODEPILOT_CORE`。

```powershell
.\clash-nodepilot-cli.exe --core "..\verge-mihomo.exe" test -s ".\节点订阅.yaml" --limit 3 --traffic-cap-mb 60 --proxies-only --json -o ".\provider.yaml"
```

- `--json` 只把完整结果快照写到标准输出，进度、提示和本机订阅链接写到标准错误。速度字段 `downloadBps` 与 `uploadBps` 使用字节每秒，`port` 是节点原始端口。请保护含服务器、节点名及出口 IP 的结果文件。
- 使用 `--ip-quality --json` 时，节点地址在 `ipInfo.ip`。风险字段可能为 `null`。备用查询成功后，`ipInfo.fallbackReason` 记录主接口失败原因。查询失败时，`ipError` 提供原因。未启用或跳过查询时两者都无结果。
- CLI 正常完成返回 0。参数错误、取消测速、没有候选或校验失败时返回非零。即使已打印 JSON，也应检查退出码确认导出成功。Ctrl+C 在测速阶段会停止本次任务并放弃自动导出。`--serve` 会先写文件，再提供订阅，启动后按 Ctrl+C 仅结束服务。
- `--include-skipped` 额外接受仅测延迟的节点。`--include-dead` 还允许失败的节点。两者互斥，均不会绕过其他筛选条件。CLI 默认未设最大延迟。
- `--unlock` 启用服务检测，`--unlock-services` 可指定逗号分隔的服务 ID。`--require-unlock` 要求每项都取得 `unlocked`，可选 `chatgpt`、`netflix`、`youtube`、`tiktok`、`bilibili-hk`。仅能确认可达性的 `claude`、`gemini`、`openai-api`、`disney`、`primevideo` 和 `spotify` 可检测，不能作为完整解锁的必选条件。Spotify 改为只读网页探测，外置配置使用 `spotify_url`，原注册接口配置不再使用。
- `--exclude-datacenter` 需要 `--ip-quality`。`--max-loss` 的范围为 0 到 100。`--include` 和 `--exclude` 使用正则。无效选项会在启动测速前报错。
- `--rename-template` 会启用重命名。支持 `{{.Name}}`、`{{.Flag}}`、`{{.CountryCode}}`、`{{.Index}}`、`{{.Speed}}`、`{{.UploadSpeed}}`、`{{.LatencyMs}}`、`{{.Unlock}}`、`{{.IpType}}`、`{{.ExitIP}}`，同时支持 `{{Name}}` 和 `{Name}`。重名按顺序增加编号。
- `--proxies-only` 仅生成节点列表，适合作为 Provider。完整导出会重建策略组，保留规则时同步改写顶层和子规则的策略引用。复杂规则、外部资源路径及链式代理仍需确认依赖完整。`--no-validate` 关闭内核校验，结构检查仍生效。

## 配置与隐私

- 偏好文件为 `prefs.json`。Windows 在 `%LOCALAPPDATA%\clash-nodepilot`，macOS 在 `~/Library/Application Support/clash-nodepilot`，Linux 在 `$XDG_CONFIG_HOME/clash-nodepilot` 或 `~/.config/clash-nodepilot`。同目录下可放置 `unlock_probes.toml`，也可通过 `NODEPILOT_UNLOCK_PROBES` 指定，探测任务每次启动读取一次。
- 订阅输入默认遮挡。「记住来源」开启时才会明文写入偏好。升级后旧配置中的来源可在首次启动时加载，若希望继续保留，请勾选「记住来源」。否则下次保存偏好时会清除旧来源。
- Provider 支持内联节点、HTTP(S) 和文件。只有从本地根配置文件导入时才读取 Provider 的本机 `path`。相对路径基于根配置所在目录。无效的 Provider 正则会跳过该来源并记录警告。
- 请使用可信订阅和内核。实际测速、订阅更新、服务及 IP 检测都可能产生网络请求。默认启用测速 TLS 证书校验。日志对链接和常见凭据脱敏，分享前仍需检查。导出 YAML 含连接信息。本机订阅只绑定 `127.0.0.1`，链接仅供本机使用。

## 从源码运行

使用 Rust stable 和平台链接器，在含 `Cargo.toml` 的目录执行。Linux 图形依赖见 [.github/workflows/ci.yml](.github/workflows/ci.yml)。

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked --release --bins
cargo build --locked --release --no-default-features --bin clash-nodepilot-cli
cargo run --locked --release --example offline_bench
```

[离线回归测试](tests/regression.rs) 使用回环模拟响应。[性能样例](examples/offline_bench.rs) 分别生成 100、1,000、5,000 条记录，测量解析、筛选和包含大量重名的 YAML 生成。它不测公网速度、UI 帧率或真实内核吞吐。

## 代码入口

- [共享任务](src/core/workflow.rs) 管理输入、启动、测速、回收和导出校验。[引擎](src/core/engine.rs) 管理阶段与流量预算，[传输](src/core/tunnel.rs) 处理单流和多流测量。
- [桌面入口](src/gui.rs) 与 [命令行](src/cli.rs) 负责交互。桌面端的 [选中范围](src/gui/selection.rs)、[后台事件](src/gui/actions.rs)、[任务设置](src/gui/setup.rs)、[结果表](src/gui/dashboard.rs) 和 [弹窗](src/gui/dialogs.rs) 可独立维护。[本次参数](src/gui/parameters.rs) 记录启动时的测速配置。[出口 IP](src/core/unlock/ip.rs) 处理地址解析、重试和风险标记。

许可证为 [GPL-3.0](LICENSE)。
