# MacDock-Win

自包含的 Windows 10/11 macOS 风格桌面环境（基于 [Seelen UI](https://github.com/eythaann/Seelen-UI)
架构二次开发）。所有辅助能力均已内置为 Rust / TypeScript 源码编译打包，零遥测、零外部云端依赖、无上游自动更新劫持。

A self-contained macOS-style desktop shell for Windows 10/11 built on top of
[Seelen UI](https://github.com/eythaann/Seelen-UI). All helpers are compiled directly from built-in Rust and TypeScript
source with zero telemetry, zero cloud endpoints, and no upstream auto-updater calls.

---

## 核心内置模块 / Built-in Modules

### 1. `@fenghelao/macos-glass` 统一毛玻璃主题

- **程序坞（Dock）**：浮动毛玻璃底座、基于 `rAF` 阻尼插值的鱼眼放大与邻近槽位平滑让位、冷启动 3 连阻尼弹跳反馈、原生 DWM
  实时窗口缩略图预览（适配双屏与分数 DPI），以及微信 / 企业微信 / 飞书托盘未读持续闪烁提醒。
- **顶部菜单栏与启动台（Launchpad）**：半透明顶部菜单栏、聚焦应用标题排版、毛玻璃启动台弹窗与文件夹分组。
- **二级弹窗面板视觉统一**：通过 `sharedStyles` 与分组件样式统一
  `.slu-std-popover`、`weg-preview`、控制中心（`quick-settings`）、右键菜单、日历、用户菜单、通知中心、系统托盘溢出菜单、网络/蓝牙/媒体/输入法弹窗、Tooltip、电源菜单与
  `Alt+Tab` 任务切换器。

### 2. 内置 `ListRun` 搜索与目录快跳 (`crates/listrun`)

- 默认快捷键 `Alt+Space` 呼出即时文件与应用启动器，支持中文拼音/片段匹配与资源管理器、系统打开/保存文件对话框目录快跳。
- 内置推荐目录预设与常见开发缓存排除规则，避免全盘扫描循环与索引膨胀。
- 与设置界面和顶部菜单栏 `@fenghelao/listrun` 插件双向联动，无需单独安装第三方软件。

### 3. 内置系统守护服务 (`slu-service` + `seelen-ui`)

- **原生任务栏抑制与崩溃保护**：就绪后自动隐藏 Windows 原生任务栏，异常退出或重启时安全恢复。
- **防休眠锁屏控制（Keep-Awake）**与**纯 Rust PawnIO Super I/O 机箱风扇控制**，全部直接编译进主工程。

---

## 常用快捷键 / Default Shortcuts

| 快捷键      | 功能                                  |
| ----------- | ------------------------------------- |
| `Alt+Space` | 呼出内置 `ListRun` 快速启动与文件搜索 |
| `Alt+Tab`   | 毛玻璃任务切换器                      |
| `Win`       | 呼出启动台（Apps Menu）               |

> 可在「设置 → 快捷键」和 `ListRun` 设置页中自定义各项快捷键与索引目录。

---

## 仓库结构 / Workspace Layout

```text
MacDock-Win/
├── src/                  # seelen-ui 主进程 (Tauri 2, Rust 2024)、前端 UI (Svelte 5 / React) 与内置主题
│   └── static/themes/
│       └── macos-glass/  # @fenghelao/macos-glass 毛玻璃主题与二级弹窗样式
├── crates/listrun/       # 内置 ListRun 启动器 (Rust 2021 + Preact)
├── libs/                 # core / positioning / slu-ipc / slu-macros / utils / ui
├── scripts/              # build.ts 与 build-preview.ps1（优化版 NSIS 安装包构建脚本）
└── .github/workflows/    # CI 检查与 v* Tag 自动构建发布流水线
```

---

## 本地构建与打包 / Local Build & Packaging

### 环境要求 / Prerequisites

- Windows 10/11 x64
- Rust (`rust-toolchain.toml` 指定的 nightly 工具链，`x86_64-pc-windows-msvc`)
- Node.js 24+ & npm

### 常用命令 / Commands

```powershell
# 安装前端依赖并构建 @seelen-ui/lib
npm ci

# 代码格式、Lint、类型检查与前端测试
npx dprint check
npx oxlint
npm run type-check
npm test

# Rust 格式、Clippy 与单元测试
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# 构建优化版 NSIS 安装包（输出至 target\debug\bundle\nsis\）
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/build-preview.ps1
```

`scripts/build-preview.ps1` 将优化构建（`opt-level=2`、`debug=none`、`strip=debuginfo`）隔离在 `target\preview`
目录中，不会污染日常开发 `target\debug` 的增量检查缓存；在本地环境默认启用 `CARGO_NET_OFFLINE=true`，在 GitHub
Actions（`CI=true`）中自动允许在线拉取依赖。

---

## GitHub Actions

- [`.github/workflows/ci.yml`](.github/workflows/ci.yml)：在 `push` / `pull_request` 到 `master` 时执行
  `dprint`、`oxlint`、`type-check`、`npm test`、`cargo fmt`、`cargo clippy` 与 `cargo test`。
- [`.github/workflows/release.yml`](.github/workflows/release.yml)：推送 `v*` 标签或手动触发时调用
  `scripts/build-preview.ps1` 构建 `MacDock-Win_<version>_x64-setup.exe` 与 `.sha256` 校验文件并上传至 GitHub Releases。

---

## 开源许可与致谢 / License & Attribution

- 主项目遵循 [GNU AGPL-3.0-or-later](./LICENSE)。
- 上游架构致谢：[eythaann/Seelen-UI](https://github.com/eythaann/Seelen-UI)。
- 内置 `crates/listrun/` 遵循其原有 [MIT License](./crates/listrun/LICENSE)。
