# ⚡ clash-nodepilot

Clash / Mihomo 节点测速、流媒体解锁检测与安全导出工具。**Rust 原生图形界面单文件版**（v2.3.0 重构版）。

单文件、零运行时依赖：无需 Node.js、无需浏览器，双击 `clash-nodepilot.exe` 即可使用；同一个可执行文件也内置无头命令行模式，方便脚本调用。

## 下载使用

前往 [Releases](https://github.com/moshuiNW/clash-nodepilot/releases) 下载最新版 **`clash-nodepilot.exe`**（Windows x64），双击运行即可。

> 测速与配置校验需要本机已安装 mihomo / Clash Meta 内核（会自动探测常见安装路径，也可通过 `--core` 参数或环境变量 `NODEPILOT_CORE` 指定）。本工具不捆绑、不自动下载内核。

## 核心特性

- **原生桌面 GUI**：基于 `eframe` / `egui` 的原生窗口（Windows 下为 GUI 子系统，无命令行黑框），自动加载系统 CJK 字体，支持深色 / 浅色主题切换。
- **实时测速表格**：延迟、丢包、下载/上传速率与进度展示，支持排序与筛选。
- **流媒体与 AI 解锁检测**：支持 ChatGPT、Claude、Gemini、OpenAI、YouTube、Netflix、Disney+、Spotify、TikTok、Prime Video、Bilibili 等服务检测。
- **安全导出**：按延迟、速度、丢包率、正则等条件筛选节点，自动重命名、策略组重指向，导出前可执行 `mihomo -t` 校验。
- **流量可控**：支持只测试前 N 个节点、调节并发数与测速时长，避免大订阅一次消耗过多流量。
- **无头 CLI 模式**：支持 `test`（拉取订阅 → 测速 → 筛选 → 校验 → 导出 YAML）与 `validate`（内核配置校验）子命令。

## 命令行用法

```powershell
# 查看帮助
.\clash-nodepilot.exe --help

# 无头测速并导出（订阅链接或本地 YAML 路径均可）
.\clash-nodepilot.exe test -s "<订阅链接或本地YAML路径>" --limit 20 -o out.yaml

# 指定 mihomo 内核路径
.\clash-nodepilot.exe --core "D:\path\to\mihomo.exe" test -s "<订阅链接或本地YAML路径>" --limit 20 -o out.yaml

# 使用 mihomo -t 校验已有 YAML 配置
.\clash-nodepilot.exe validate out.yaml
```

也可以设置环境变量 `NODEPILOT_CORE` 指定内核路径。

## 从源码构建

需要 Rust 工具链（edition 2021）：

```bash
cargo build --release
```

编译产物位于 `target/release/clash-nodepilot.exe`。

## 隐私说明

- 订阅链接仅在本地用于拉取节点配置，请勿将包含真实订阅地址或凭据的配置文件提交到公开仓库。
- `.gitignore` 已默认忽略 `config*.yaml`、`sub*.yaml`、`nodepilot_*.yaml` 等常见本地配置/导出文件。

## License

GPL-3.0
