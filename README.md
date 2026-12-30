# Clash NodePilot

[![CI](https://github.com/moshuiNW/clash-nodepilot/actions/workflows/ci.yml/badge.svg)](https://github.com/moshuiNW/clash-nodepilot/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/moshuiNW/clash-nodepilot)](https://github.com/moshuiNW/clash-nodepilot/releases/latest)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey)

Clash / Mihomo 节点测速、流媒体与 AI 解锁检测、出口 IP 纯净度筛选工具。

基于 **Rust** 编写，提供**原生桌面 GUI** 与**独立命令行（CLI）**两个程序。它们复用同一套测速、筛选与导出逻辑，直接调用你本机已有的 **Mihomo 内核**对真实节点发起测试，按延迟、下载/上传速度、解锁能力和出口 IP 风险筛选后，生成可直接使用的 YAML 配置或临时本机订阅。

> **告别黑盒与流量焦虑**：逐节点实时展示进度与流量消耗，支持流量预算、单节点限额、达标早停，导出前自动执行 `mihomo -t` 校验，避免坏配置覆盖好配置。

## 目录

- [功能亮点](#功能亮点)
- [下载与安装](#下载与安装)
- [桌面图形版快速上手](#桌面图形版快速上手)
- [命令行用法](#命令行用法)
- [结果指标说明](#结果指标说明)
- [流媒体与 AI 解锁检测](#流媒体与-ai-解锁检测)
- [出口 IP 查询与自定义探测](#出口-ip-查询与自定义探测)
- [配置与隐私](#配置与隐私)
- [从源码构建与测试](#从源码构建与测试)
- [常见问题](#常见问题)
- [代码结构与许可证](#代码结构与许可证)

## 功能亮点

- **双程序共享内核逻辑**：桌面版（`clash-nodepilot`）提供原生窗口交互；独立 CLI（`clash-nodepilot-cli`）不依赖任何 GUI 库，适合脚本批处理、服务器或无桌面环境。
- **真实内核测速**：通过本机 `mihomo` / `verge-mihomo` 等内核启动临时实例进行 HTTP 延迟探测与多流下载/上传测速，结果贴近真实代理表现。
- **流媒体与 AI 解锁**：内置 11 项服务探测（ChatGPT、Claude、Gemini、OpenAI API、Netflix、Disney+、YouTube Premium、Spotify、TikTok、Prime Video、哔哩哔哩港澳台），区分“完整解锁”“仅网页/部分地区可用”“需人机验证”“接口可达”等状态，支持外置 TOML 更新探测地址而无需重新编译。
- **出口 IP 与纯净度筛选**：通过被测节点查询出口 IP（默认 `ipapi.is`，超时或限流自动回退 `ipify`），识别机房 / 代理 / VPN 风险标记，可一键排除机房 IP。
- **精细流量控制**：支持按 `server:port:type` 去重、`/24` 网段打散、节点数量上限、单节点下载流量上限、全局测速正文预算、达标早停，多维度防止大订阅跑光套餐流量。
- **灵活筛选与导出**：按延迟、速度、探测失败率、正则表达式、解锁服务、出口 IP 属性组合筛选；支持可视化勾选、自定义重命名模板、策略组重建、仅导出 `proxies`（作 Provider）以及导出后启动临时本机订阅。
- **安全写入与隐私保护**：导出前默认执行结构检查与 `mihomo -t` 内核校验；界面默认遮挡订阅来源，日志对链接与常见凭据自动脱敏，临时本机订阅只监听 `127.0.0.1`。

## 下载与安装

### 1. 下载预编译程序（Windows x64）

前往 [Releases](https://github.com/moshuiNW/clash-nodepilot/releases/latest) 下载最新版本，Windows 发行版包含两个独立可执行文件：

| 文件 | 类型 | 适用场景 |
|---|---|---|
| `clash-nodepilot.exe` | 桌面图形版（GUI） | 双击打开桌面窗口（无命令行黑框），鼠标点选、查看表格、勾选节点并导出 |
| `clash-nodepilot-cli.exe` | 命令行版（CLI） | 在 PowerShell / CMD / 脚本中运行，输出文本表格或 JSON，便于自动化 |

> Linux 与 macOS 用户请从[源码构建](#从源码构建与测试)，CI 已在 `ubuntu-latest`、`windows-latest`、`macos-latest` 三平台通过编译、Clippy 与测试检查。

**关于 Windows SmartScreen 提示**：程序未购买商业代码签名证书，首次运行可能出现“Windows 已保护你的电脑”。请点击 **「更多信息」→「仍要运行」**；也可以先在 PowerShell 中核对文件哈希与 Release 页面公布的 SHA-256 是否一致：

```powershell
Get-FileHash .\clash-nodepilot.exe -Algorithm SHA256
Get-FileHash .\clash-nodepilot-cli.exe -Algorithm SHA256
```

### 2. 准备 Mihomo 内核（必需）

本工具**不捆绑、也不自动下载代理内核**，测速和 `mihomo -t` 配置校验都需要本机已安装 Mihomo 兼容内核（如 `mihomo.exe`、`verge-mihomo.exe`、`clash-meta` 等）。

程序会按以下顺序自动查找内核：
1. 显式指定的路径（GUI 右上角手动选择、CLI 的 `--core` 参数或环境变量 `NODEPILOT_CORE`）。
2. **正在运行的进程**（Windows）：检测系统中正在运行的 `mihomo` / `verge-mihomo` 内核进程，或 Clash Verge、Mihomo Party、FlClash、Clash Nyanpasu 等客户端所在目录（因此自定义安装到 D/E 盘也能找到）。
3. 常见安装目录、用户目录与系统 `PATH` 环境变量。

如果自动探测失败：
- **桌面版**：点击右上角内核状态区域，手动选择 `mihomo.exe` 或 `verge-mihomo.exe`。
- **命令行**：传入 `--core "C:\path\to\mihomo.exe"` 或设置环境变量 `$env:NODEPILOT_CORE = "C:\path\to\mihomo.exe"`。

## 桌面图形版快速上手

1. **启动与内核确认**：双击 `clash-nodepilot.exe`。右上角显示内核状态，若未自动找到可点开手动选取 `verge-mihomo.exe` 或 `mihomo.exe`。
2. **输入节点来源**：选择本地配置文件，或粘贴 HTTP(S) 订阅链接、YAML、URI 列表及其 Base64 文本。支持常见的 SS、VMess、VLESS、Trojan、Hysteria2、TUIC 节点链接。单份输入最多 32 MiB，YAML 支持顶层节点数组或 `proxies` 字段。
3. **调整测速设置（建议首次先限量）**：点击「测速设置」限制节点数量及总流量。
   - **标准模式**：默认单节点串行下载，每节点 2 条连接，单次 4 秒，每节点最多 50 MiB（**总预算默认不限**）。
   - **极速模式**：2 节点并发、每节点 2 条连接、单次 2 秒，延迟超过 1,500 ms 时跳过下载。
   - 切换预设模式会保留已勾选的附加检测选项（如服务解锁、出口 IP 检测等）。
4. **开始测速与查看详情**：开始后可随时停止。顶部显示本次预设、延迟轮次、下载时长、连接数和并发节点数。测速中或完成后点「本次参数」，可查看启动时生效的超时、预算、早停、上传、服务和 IP 检测等设置（修改下一次任务的设置不会改变本次记录）。点表头排序，点「详情」查看抖动、失败率、传输量、服务响应和跳过原因；窄窗口会自动隐藏部分次要列。
5. **勾选要保留的节点**：每一行都可以勾选。
   - 「勾选当前列表」：把当前分类和搜索结果追加进勾选范围。
   - 「仅选可导出项」：将选择替换为当前列表中符合导出条件的节点。
   - 勾选后会自动开启「仅勾选项」，点「清空勾选」会同时关闭它。分类、搜索及导出条件仍然生效。
   - 勾选数与可导出数不一致时，将鼠标停在复选框上即可查看未入选原因；无效的导出条件会阻止导出。
6. **预览并导出 / 启动本机订阅**：打开「预览并导出」查看最终节点名称与内容。可调整策略组、规则保留、重命名规则和保存路径，也可以直接启动临时本机订阅。两种方式使用同一份预览结果，默认均执行结构检查及 `mihomo -t` 内核校验。导出会覆盖目标文件，首次使用建议另存为新文件。关闭订阅、开始新测速或退出程序都会自动停止旧的临时订阅服务。

**从旧版（≤ v2.5.x）升级注意**：桌面版不再默认限制导出延迟。首次加载旧偏好时，程序会清除原来的 `800 ms` 导出上限并保留其他数值。由于旧版无法区分默认值与手动填写的 800 ms，如果你确实需要此上限，请在「导出条件」中重新填写一次。测速设置中的“高延迟阈值”仅控制是否跳过下载测速，与导出上限互不影响。

## 命令行用法

在命令行中使用 `clash-nodepilot-cli`（Windows 下为 `clash-nodepilot-cli.exe`）。桌面版 `clash-nodepilot` 也内置了相同的子命令。

> 提示：使用命令行参数直接传入订阅 URL 可能会被本机进程列表或终端历史记录保存。如果介意，可将订阅内容保存到本地 YAML 文件后用 `-s .\节点订阅.yaml` 传入。

### 常用示例

```powershell
# 查看完整帮助
.\clash-nodepilot-cli.exe test --help

# 基础测速 + 导出：只测前 10 个节点，限制总流量 100 MiB，达到 3 个 5 MiB/s 以上节点后早停
.\clash-nodepilot-cli.exe test -s ".\节点订阅.yaml" --limit 10 --dedup --traffic-cap-mb 100 --max-download-mb 20 --early-stop 3 --early-stop-speed 5 --min-download 5 --rename -o ".\out.yaml"

# 使用 mihomo -t 校验已有 YAML 配置
.\clash-nodepilot-cli.exe validate ".\out.yaml"

# 手动指定内核路径（--core 放在子命令前）
.\clash-nodepilot-cli.exe --core "..\verge-mihomo.exe" test -s ".\节点订阅.yaml" --limit 3 --traffic-cap-mb 60 --proxies-only -o ".\provider.yaml"

# 流媒体 + 出口 IP 综合筛选：要求解锁 ChatGPT 与 Netflix，排除机房 IP，输出 JSON 快照
.\clash-nodepilot-cli.exe test -s ".\节点订阅.yaml" --limit 50 --unlock --unlock-services chatgpt,netflix --require-unlock chatgpt --ip-quality --exclude-datacenter --json -o ".\filtered.yaml"

# 导出完成后启动临时本机 HTTP 订阅（只监听 127.0.0.1），按 Ctrl+C 停止服务
.\clash-nodepilot-cli.exe test -s ".\节点订阅.yaml" --limit 20 --min-download 10 --serve -o ".\served.yaml"
```

### 参数参考

#### 全局选项与子命令

| 选项 / 子命令 | 说明 |
|---|---|
| `--core <路径>` | 指定 mihomo / clash-meta 内核路径（放在子命令前，或设置环境变量 `NODEPILOT_CORE`） |
| `-h, --help` / `-V, --version` | 查看帮助 / 版本 |
| `test` | 拉取订阅 → 测速 → 筛选 → `mihomo -t` 校验 → 导出 YAML |
| `validate <文件>` | 调用 mihomo `-t` 校验指定 YAML 文件（通过输出 `PASS`，失败输出 `FAIL` 并返回非零退出码） |

#### `test` 子命令参数

| 分类 | 参数 | 默认值 | 说明 |
|---|---|---|---|
| 输入 | `-s, --source <来源>` | *必填* | 订阅链接 (http/https)、本地 YAML 路径、Base64 或 URI 节点列表 |
| 输入 | `-o, --output <路径>` | `nodepilot_时间戳.yaml` | 导出 YAML 保存路径 |
| 输入 | `--ua <User-Agent>` | `clash-verge/1.3.8` | 拉取订阅时使用的 User-Agent |
| 输入 | `--limit <N>` | `0`（全部） | 只测试前 N 个节点（建议大订阅先设小数值试跑） |
| 输入 | `--dedup` | 关闭 | 测速前按 `server:port:type` 去重 |
| 输入 | `--no-shuffle` | 关闭（默认打散） | 禁用按 CIDR `/24` 网段打散排序 |
| 输入 | `--ipv6` | 关闭 | 启用内核 IPv6 支持 |
| 测速 | `--latency-conc <N>` | `12`（1–64） | 延迟测试并发数 |
| 测速 | `--download-conc <N>` | `1`（1–16） | 同时下载测速的节点并发数 |
| 测速 | `--download-streams <N>` | `2`（1–6） | 单节点并行 HTTP 下载连接数 |
| 测速 | `--duration <秒>` | `4`（最少 2） | 单节点下载测速时长 |
| 测速 | `--max-download-mb <MiB>` | `50`（0=不限） | 单节点最大下载流量上限 |
| 测速 | `--traffic-cap-mb <MiB>` | `0`（不限） | 所有节点下载与上传正文共享的总流量预算（不含探测及协议开销） |
| 早停 | `--early-stop <N>` | `0`（关闭） | 找到 N 个达标节点后不再启动新下载 |
| 早停 | `--early-stop-speed <MiB/s>` | `5.0` | 达标早停的速度阈值 |
| 附加检测 | `--upload` | 关闭 | 启用上传测速 |
| 附加检测 | `--unlock` | 关闭 | 启用流媒体与 AI 解锁检测 |
| 附加检测 | `--unlock-services <ID,...>` | 全部内置服务 | 仅检测指定服务（逗号分隔，需配合 `--unlock`），如 `chatgpt,netflix` |
| 附加检测 | `--ip-quality` | 关闭 | 查询节点出口 IP 与风险信息 |
| 附加检测 | `--insecure-tls` | 关闭 | 跳过测速通道 TLS 证书校验（不推荐，仅用于自签/调试环境） |
| 筛选 | `--max-latency <ms>` | `0`（不限） | 最大延迟（CLI 默认不设最大延迟上限） |
| 筛选 | `--min-download <MiB/s>` | `0`（不限） | 最低下载速度 |
| 筛选 | `--max-loss <百分比>` | `100`（0–100） | 最大 HTTP 探测失败率 |
| 筛选 | `--include <正则>` | 空 | 节点名必须匹配的正则 |
| 筛选 | `--exclude <正则>` | 空 | 节点名排除的正则 |
| 筛选 | `--require-unlock <ID,...>` | 无 | 必须完整解锁（`unlocked`）的服务列表，需配合 `--unlock` |
| 筛选 | `--exclude-datacenter` | 关闭 | 排除机房/代理/VPN 及未获取到数据的出口 IP（需配合 `--ip-quality`） |
| 筛选 | `--include-skipped` | 关闭 | 导出时额外允许“仅测延迟”的跳过节点（与 `--include-dead` 互斥） |
| 筛选 | `--include-dead` | 关闭 | 导出时允许失败和跳过的节点（默认仅导出下载成功节点） |
| 导出 | `--rename` | 关闭 | 按地区 + 速度自动重命名节点 |
| 导出 | `--rename-template <模板>` | 无 | 自定义重命名模板（设置后自动开启重命名） |
| 导出 | `--group-name <名称>` | `🚀 节点选择` | 主策略组名称 |
| 导出 | `--no-auto-groups` | 关闭 | 不生成自动选择 / 故障转移策略组 |
| 导出 | `--no-keep-rules` | 关闭 | 不保留原配置中的规则 |
| 导出 | `--proxies-only` | 关闭 | 仅导出 `proxies` 节点列表（适合作为 `proxy-providers`） |
| 导出 | `--no-validate` | 关闭 | 跳过导出前的 `mihomo -t` 内核校验（结构检查仍生效） |
| 输出 | `--json` | 关闭 | 将完整结果快照以 JSON 输出到 stdout（日志与进度输出到 stderr） |
| 输出 | `--serve` | 关闭 | 导出后启动临时本机 HTTP 订阅服务（仅监听 `127.0.0.1`），按 Ctrl+C 退出 |

### JSON 输出、重命名模板与退出码

- **`--json` 行为**：stdout 只输出完整结果 JSON 快照；进度、提示和本机订阅链接均写入 stderr，因此可以放心将 stdout 重定向给 `jq` 或其他程序解析。速度字段 `downloadBps` 与 `uploadBps` 单位为**字节每秒（B/s）**，`port` 为节点原始端口。
- **出口 IP 字段**：使用 `--ip-quality --json` 时，出口 IP 在 `ipInfo.ip`；风险标记字段可能为 `null`（代表信息未知，而非无风险）；主接口失败但备用接口成功时，失败原因记录在 `ipInfo.fallbackReason`；查询整体失败时原因写入 `ipError`。未启用或跳过查询时这两个字段为空。
- **退出码与中断**：正常完成返回 `0`；参数错误、取消测速、没有候选节点或校验失败均返回非零。即使已经打印了 JSON，也建议检查退出码确认导出成功。`Ctrl+C` 在测速阶段会终止本次任务并**放弃自动导出**；在 `--serve` 阶段（文件已写盘）按 `Ctrl+C` 仅停止临时订阅服务。
- **重命名模板**：支持 `{{.Name}}`、`{{.Flag}}`、`{{.CountryCode}}`、`{{.Index}}`、`{{.Speed}}`、`{{.UploadSpeed}}`、`{{.LatencyMs}}`、`{{.Unlock}}`、`{{.IpType}}`、`{{.ExitIP}}`，同时兼容 `{{Name}}` 和 `{Name}` 写法。遇到重名会自动按顺序追加编号。示例：
  ```powershell
  .\clash-nodepilot-cli.exe test -s ".\节点订阅.yaml" --rename-template "{{.Flag}} {{.CountryCode}} {{.Index}} | {{.Speed}}" -o out.yaml
  ```
- **导出规则依赖**：完整导出会重建策略组；保留规则时同步改写顶层和子规则中的策略引用。复杂规则、外部资源路径及链式代理仍建议导出后确认依赖完整。`--proxies-only` 只生成节点列表，最适合给 `proxy-providers` 使用。

## 结果指标说明

| 指标 / 状态 | 计算方式与限制 |
|---|---|
| **下载成功** | 延迟可达且取得正的有效下载样本。默认只导出这一类节点；可选的上传测试失败不会抹掉已取得的下载成绩。 |
| **仅延迟（跳过）** | 延迟测试成功，但因延迟阈值、达标早停或流量预算而未执行/未完成下载。默认不导出，需显式允许（`--include-skipped` 或对应界面选项）；若设置了最低下载速度大于 0 仍会被排除。 |
| **探测失败率** | HTTP 延迟探测失败轮次所占比例，**不能等同于网络 ICMP 链路丢包率**。 |
| **下载 / 上传速率** | 表中单位使用 MiB/s（`1 MiB = 1,048,576` 字节）。同一节点的多条下载流共享测速时间窗口；上传速率按交给 HTTP 传输层的正文统计，不代表服务端已确认接收。 |
| **流量预算** | 所有节点的下载与上传正文共享总预算；断流、回退或取消前已消耗的传输正文会计入用量。预算不包含拉取订阅、延迟与附加检测、协议开销或在途流量，因此运营商实际扣费流量可能略高。 |
| **达标早停** | 达到指定数量的达标节点后，停止发起新的下载任务，但已经开始下载的任务会继续跑完。早停门槛与最终导出的最低下载速度是分开设置的。 |
| **服务检测** | 默认仅在下载成功后运行。结果反映当前探测条件下的可达性/解锁状态，**不能保证账号权限、实际播放或地区策略长期有效**。 |
| **出口 IP** | 测速前勾选「出口 IP 检测」（CLI 为 `--ip-quality`）后，仅对下载成功的节点查询。在桌面版点击表中地址即可复制，「详情」中可查看备用查询记录或失败原因。只有机房、代理、VPN 三项**均明确为否**时，才算通过“排除机房”筛选（信息未知的风险字段不会被当作安全）。 |

## 流媒体与 AI 解锁检测

| 服务 ID | 名称 | 可用于 `--require-unlock` | 说明 |
|---|---|:---:|---|
| `chatgpt` | ChatGPT | ✅ | 综合 trace 地区、合规接口与 iOS 接口判断完整/仅网页/仅 App 可用 |
| `netflix` | Netflix | ✅ | 检测自制剧与完整片库解锁情况，识别区域（区分 `originals_only` 等状态） |
| `youtube` | YouTube Premium | ✅ | 检测 Premium 可用地区 |
| `tiktok` | TikTok | ✅ | 解析页面区域信息 |
| `bilibili-hk` | 哔哩哔哩港澳台 | ✅ | 通过港澳台限定番剧接口判断 |
| `claude` | Claude | ❌（可检测） | 仅能确认接口/页面可达（`reachable`）及是否遇到验证/拦截 |
| `gemini` | Gemini | ❌（可检测） | 仅能确认页面可达性 |
| `openai-api` | OpenAI API | ❌（可检测） | 检测 API 端点可达与未授权响应特征 |
| `disney` | Disney+ | ❌（可检测） | 检测页面可达与拦截特征 |
| `primevideo` | Prime Video | ❌（可检测） | 检测页面区域标识，不能单独保证影片解锁 |
| `spotify` | Spotify | ❌（可检测） | 只读网页探测（使用 `spotify_url` 配置项） |

> - 标记 ❌ 的服务也可以配合 `--unlock --unlock-services claude,gemini,...` 开启并在结果表中查看探测状态，但由于只能确认可达性、不能确认账号权益或完整解锁，传入 `--require-unlock` 时会被程序拒绝并给出提示。
> - 如果使用了 `--unlock-services` 限定检测范围，则 `--require-unlock` 中列出的服务必须包含在 `--unlock-services` 内。

## 出口 IP 查询与自定义探测

### 出口 IP 查询与回退

默认通过当前被测节点请求 `https://api.ipapi.is/`。当主接口超时、限流或未返回有效地址时，会在剩余超时时间内通过**同一个被测节点**回退请求 `https://api64.ipify.org?format=json`。

- 解析器支持 IPv4、IPv6、纯文本地址以及包含 `ip` 字段的 JSON 响应。
- 即使主接口返回有效 IP 但缺少风险字段，也会保留地址并标注“风险未知”或“信息不完整”，不会误报为无风险。
- Google 人机验证提示会被单独探测，不决定是否显示出口 IP。
- ASN 所属国家相同不能证明 IP 是原生或住宅属性，筛选时请结合风险字段综合判断。

### 外置探测配置 `unlock_probes.toml`

部分流媒体片库 ID 或接口地址可能随时间失效。你可以在 `prefs.json` 所在目录放置 `unlock_probes.toml`，或通过环境变量 `NODEPILOT_UNLOCK_PROBES` 指定其完整路径。每次开始新测速任务时会重新读取。

该文件支持**部分覆盖**（未写的字段自动使用内置默认值），常用字段示例：

```toml
# 修改出口 IP 主查询接口
ip_quality_url = "https://api.ipapi.is/"

# 备用 IP 查询接口：默认（不写此行）在默认主接口失败时回退 ipify；
# 自定义了 ip_quality_url 后默认不再自动调用公共备用接口，除非在此显式指定；
# 若使用内置主接口但想彻底关闭备用查询，填写空字符串：
ip_fallback_url = ""

# 流媒体探测地址（接口变动时可自行更新，无需重新编译）
netflix_title_a = "https://www.netflix.com/title/70143836"
netflix_title_b = "https://www.netflix.com/title/81280792"
spotify_url = "https://open.spotify.com/"
chatgpt_trace_url = "https://chatgpt.com/cdn-cgi/trace"
bilibili_hk_url = "https://api.bilibili.com/pgc/player/web/playurl?ep_id=98603&qn=64&fnval=16"
```

> 注意：若 `NODEPILOT_UNLOCK_PROBES` 指向的文件不存在或 TOML 语法错误，程序会明确报错提示，而不是静默忽略。

## 配置与隐私

- **偏好文件 `prefs.json`**：
  - Windows：`%LOCALAPPDATA%\clash-nodepilot`
  - macOS：`~/Library/Application Support/clash-nodepilot`
  - Linux：`$XDG_CONFIG_HOME/clash-nodepilot`（未设置时为 `~/.config/clash-nodepilot`）
  - `unlock_probes.toml` 默认也从上述目录读取（优先级低于环境变量 `NODEPILOT_UNLOCK_PROBES`）。
- **订阅来源默认遮挡**：桌面版输入框默认对订阅链接打码。只有勾选「记住来源」后，来源地址才会以明文写入 `prefs.json`。从旧版升级后，历史偏好中的来源可在首次启动时加载，若希望继续保留请勾选「记住来源」，否则下次保存偏好时旧来源会被清除。
- **Provider 读取规则**：支持内联节点、HTTP(S) 链接和本地文件 Provider。只有从本地根配置文件导入时才读取 Provider 的本机 `path`（相对路径基于根配置文件所在目录解析），以避免远程订阅引用你本机的任意文件。无效的 Provider 正则会跳过并记录警告。
- **网络安全与脱敏**：默认启用测速通道的 TLS 证书校验（除非显式指定 `--insecure-tls`）。日志会对链接与常见凭据（token、密码等）做脱敏处理，但分享日志或截图前仍请自行检查。导出的 YAML 和 `--json` 输出包含服务器地址、节点名及出口 IP 等敏感信息，请妥善保管。本机临时订阅只绑定 `127.0.0.1`，链接仅供本机使用（局域网其他设备无法直接访问）。

## 从源码构建与测试

需要 Rust stable 工具链（edition 2021）及平台链接器。

### 1. 编译构建

```sh
# 编译默认版本（桌面 GUI + 内置 CLI）与独立 CLI（带默认 GUI 特性）
cargo build --locked --release --bins

# 仅编译纯命令行版（不拉取 eframe/egui 等 GUI 依赖，适合服务器/无头环境）
cargo build --locked --release --no-default-features --bin clash-nodepilot-cli
```

编译产物位于 `target/release/` 下（Windows 为 `clash-nodepilot.exe` 与 `clash-nodepilot-cli.exe`，Linux/macOS 无 `.exe` 后缀）。

**Linux 桌面版依赖**：无头纯 CLI 无需额外系统图形库；编译桌面 GUI 需要 X11 / Wayland / GTK 等开发库（与 CI 一致，Debian/Ubuntu 系执行）：

```sh
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  libx11-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libxkbcommon-dev libwayland-dev libgtk-3-dev libgl1-mesa-dev pkg-config
```

### 2. 代码检查与测试

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo run --locked --release --example offline_bench
```

- **测试体系**：单元测试覆盖各核心模块；[离线回归测试](tests/regression.rs) 全部使用本地回环（`127.0.0.1`）模拟响应，不依赖外网和个人订阅。
- **性能样例**：[性能基准样例](examples/offline_bench.rs) 分别生成 100、1,000、5,000 条模拟记录，测量解析、筛选和包含大量重名时的 YAML 生成耗时（不测公网速度、UI 帧率或真实内核吞吐）。
- **持续集成**：GitHub Actions 在 `ubuntu-latest`、`windows-latest`、`macos-latest` 上执行格式检查、Clippy、测试与无 GUI CLI 构建检查，并在推送 `v*` 标签时执行双二进制 Release 构建。

## 常见问题

**Q1：启动后提示找不到 Mihomo 内核怎么办？**
先确认本机确实安装了 Mihomo 兼容内核，或者已经打开了 Clash Verge / Mihomo Party 等客户端（桌面版会自动从正在运行的进程路径反查内核）。仍找不到时，在桌面版右上角手动选择 `verge-mihomo.exe` / `mihomo.exe`，或在 CLI 中通过 `--core` / `NODEPILOT_CORE` 指定完整路径。

**Q2：测速一次会消耗多少订阅流量？**
默认每个节点最多下载 `50 MiB`、测速 `4` 秒，总预算默认不限。节点很多时流量消耗可能较大，强烈建议首次运行设置 `--limit`（或界面中的节点数量上限）以及 `--traffic-cap-mb`（总流量预算），或开启「达标早停」。

**Q3：为什么我勾选了 N 个节点，导出的却比 N 少？**
勾选范围还会受到当前分类、搜索关键词和「导出条件」（如延迟、最低速度、必须解锁的服务、排除机房等）的共同过滤。将鼠标悬停在复选框上（或点击导出预览中的提示）可以查看每个节点未入选的具体原因。

**Q4：导出的 YAML 能在其他设备或软路由上用吗？本机订阅链接呢？**
导出的 YAML 文件是普通 Clash/Mihomo 配置文件，可以直接拷贝到任何支持 Mihomo 内核的设备上使用。但 `--serve` 或界面启动的“临时本机订阅”只监听 `127.0.0.1`，只能给同一台电脑上的客户端使用。

**Q5：程序会收集或上传我的订阅吗？**
不会。程序完全在你的本机运行，只在执行测速、拉取订阅以及你主动开启的服务解锁/出口 IP 检测时向你指定的目标发起网络请求。导出的配置和测速结果也只保存在你本机指定位置。

## 代码结构与许可证

### 代码入口导览

| 模块 | 职责 |
|---|---|
| [src/core/workflow.rs](src/core/workflow.rs) | 共享任务流程：输入加载、启动、测速回收与导出前校验 |
| [src/core/engine.rs](src/core/engine.rs) | 测速引擎：阶段编排、并发调度、流量预算与早停 |
| [src/core/tunnel.rs](src/core/tunnel.rs) | 底层传输：单流/多流测速、延迟探测与超时控制 |
| [src/core/subscription.rs](src/core/subscription.rs) 及 [subscription/](src/core/subscription/) | 订阅拉取、YAML / Base64 / URI 解析、去重与 Provider 处理 |
| [src/core/unlock.rs](src/core/unlock.rs) 及 [unlock/](src/core/unlock/) | 流媒体/AI 解锁检测、外置 TOML 配置与出口 IP 查询/回退/风险判断 |
| [src/core/exporter.rs](src/core/exporter.rs) / [server.rs](src/core/server.rs) | YAML 导出、策略组与规则改写、临时本机订阅 HTTP 服务 |
| [src/core/finder.rs](src/core/finder.rs) / [manager.rs](src/core/manager.rs) | 本机内核探测与临时 `mihomo` 子进程生命周期管理 |
| [src/gui.rs](src/gui.rs) 与 [src/gui/](src/gui/) | 桌面端界面：选中范围、后台事件、测速设置、结果表格、弹窗、参数快照与偏好存储 |
| [src/cli.rs](src/cli.rs) / [src/bin/cli.rs](src/bin/cli.rs) | 共享 CLI 参数定义与执行逻辑、独立 CLI 二进制入口 |

### 许可证

本项目基于 [GPL-3.0](LICENSE) 许可证开源。
