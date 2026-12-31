# CogNexus (`cnx`)

[English](README.md) | 简体中文

面向概念、认知与术语的本地优先知识库工具集。笔记以纯文本存放在 Obsidian 仓库中，支持通过毫秒级 CLI 与桌面浮窗速查词条、通过 Windows Command Palette 速记，并可构建静态概念图谱站点发布到 GitHub Pages。

## 自托管知识库与规范文档

项目用 [`docs/`](docs/) 下的纯文本 Obsidian 笔记记录产品范围、核心概念与工程契约。知识库配置位于 [`.agents/config/cognexus/config.toml`](.agents/config/cognexus/config.toml)（或仓库根目录的 `.cnx.toml`）。

- [`docs/CogNexus.md`](docs/CogNexus.md) 介绍产品定位、使用方式和 MVP 范围。
- [`docs/Core Concept.md`](docs/Core%20Concept.md) 汇集存储、检索和补链等概念笔记。
- [`docs/Architecture.md`](docs/Architecture.md) 定义索引范围、路径标识、Unicode 字节映射、SQLite WAL 快照与原子 CAS 写入规则。
- [`docs/CLI Contract.md`](docs/CLI%20Contract.md) 说明命令行参数、JSON 输出结构、退出码与延迟分级。

## 仓库结构

- [`crates/cnx-core`](crates/cnx-core)：核心索引引擎，包含 CommonMark + OFM 扫描器、Aho-Corasick 词界词典与 trigram FTS5 语境检索、确定性自动补链、图谱预算裁剪、原子 CAS 写入及六态 Obsidian IPC 桥接
- [`crates/cnx-cli`](crates/cnx-cli)：对齐 Obsidian CLI 习惯的 `cnx` 命令行工具，支持普通笔记与概念词条读写，包含 `init`、`active`、`vault`、`vaults`、`files`、`file`、`read`、`get`、`search`、`links`/`rel`、`backlinks`、`link`/`autolink`、`create`/`new`、`append`、`cap`、`open`、`ob`、`unresolved`、`orphans`、`doctor`、`sync` 与 `config` 子命令
- [`apps/cnx-float`](apps/cnx-float)：基于 Tauri v2 与 `pretty-aui` 的桌面浮窗快速切换器，支持实时模糊搜索、新建笔记、在 Obsidian 中打开已有笔记、每日速记与自定义快捷键设置
- [`extensions/cnx-cmdpal`](extensions/cnx-cmdpal)：基于 `Microsoft.CommandPalette.Extensions` 的 Windows PowerToys Command Palette 进程外 WinRT/COM 扩展与 MSIX 打包配置
- [`.github/jekyll-obsidian.yml`](.github/jekyll-obsidian.yml)：基于上游 `jekyll-obsidian` `kb` 主题的 GitHub Pages 静态站点发布配置
- [`fixtures/conformance`](fixtures/conformance)：Rust（`cnx-core`）与 Ruby（`jekyll-obsidian`）共用的跨引擎一致性测试向量

## 快速开始

### 从源码安装

请先安装 Rust 1.88+、Cargo 和本机 C/C++ 编译工具链（Windows 使用 MSVC）。安装浮窗还需要 Node.js 22+、pnpm 12+ 和下列平台依赖。

- 在 **Windows** 上，确保已安装 WebView2 Runtime。
- 在 **Ubuntu、Debian 或 WSLg** 上，安装 Tauri 依赖的开发库。

  ```bash
  sudo apt-get update && sudo apt-get install -y libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev
  ```

在仓库根目录运行对应脚本。默认同时安装 `cnx` 和 `cnx-float`，并自动构建和嵌入浮窗前端资源。

| 终端 | 全部安装 | 仅安装 CLI | 仅安装浮窗 |
| --- | --- | --- | --- |
| Bash（Linux、WSL、Windows Git Bash） | `bash scripts/install.sh` | `bash scripts/install.sh cli` | `bash scripts/install.sh float` |
| Windows PowerShell | `.\scripts\install.ps1` | `.\scripts\install.ps1 cli` | `.\scripts\install.ps1 float` |

如果 PowerShell 限制运行本地脚本，可用 `powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\scripts\install.ps1` 仅为本次安装指定执行策略。

请将 Cargo 的二进制目录加入 `PATH`。Git Bash 和 PowerShell 默认将 Windows 版程序安装到 `%USERPROFILE%\.cargo\bin`。WSL 默认将 Linux 版程序安装到 `~/.cargo/bin`，即使知识库位于 `/mnt/<drive>` 也能快速启动。在同一份源码目录中切换 Windows 和 WSL 时，pnpm 可能会重建 `apps/cnx-float/node_modules`。

### 命令行（`cnx`）

```bash
# 将当前目录初始化为 CogNexus 仓库，或切换在非库路径下的默认活动仓库：
cnx init
cnx active my-notes

cnx vaults
cnx vault
cnx sync
cnx files
cnx read file="Auto Link"
cnx "Auto Link"
cnx search query="example sentences" limit=5
cnx link -p "docs/Synthetic Clippings.md"
# 在私有仓库中新建或追加普通 Markdown 笔记（支持 `vault=<Obsidian库名>` 或 `--vault <路径>`）：
cnx vault=my-notes create -N "Meeting Notes" content="# Agenda\n- Review milestones"
cnx vault=my-notes append file="Meeting Notes" content="- Follow up next week"
# 在非仓库目录或公开仓库中运行 `cnx cap` 时，会自动写入通过 `cnx active <vault>` 切换的
# 私有默认仓库，也可通过 `--vault <private-vault>` 显式指定私有仓库：
cnx --vault /path/to/private-vault cap "Capture a thought into today's daily note"
cnx doctor
```

### 桌面浮窗应用（`cnx-float`）

`cnx-float` 是基于 Tauri v2 的桌面浮窗快速切换器，支持全局快捷键唤起、实时模糊搜索、新建笔记、每日速记与快捷键设置，编译时会将全部前端资源直接内嵌进原生可执行文件中。

创建笔记后，浮窗会自动隐藏，不会唤起 Obsidian。要在 Obsidian 中打开笔记，请在搜索结果中选中它并按 Enter。

搜索框左侧显示当前仓库名。切换仓库会同步更新本系统的 `cnx active` 默认仓库。要添加文件夹，请选 **Manage vaults…**，在 Obsidian 中将文件夹作为仓库打开。回到浮窗后，仓库列表会刷新。

点击仓库名右侧的文件夹按钮，选择新笔记的存放位置。每次打开都会重新读取当前仓库允许写入的目录，包含空目录。输入路径可即时筛选，用方向键和 Enter 选择。点击路径旁的 × 或切换仓库会恢复默认目录。直接在主搜索框输入的路径优先。文件夹选择不限制搜索范围，也不改变每日速记的位置。

鼠标停在搜索结果上时，浮窗会在正文开头上方逐行显示只读的 YAML 属性。点击双链可打开目标笔记，属性较多时可在卡片内滚动查看。浮窗只读取文件前 64 KiB 内完整的 YAML 头部。若文件在上次索引后有改动，预览会暂时显示索引中的描述和正文，可在设置面板中刷新索引以更新。

搜索框右侧提供类似浏览器的在线查询选择控件（内置 **Google** 与英文 **Wikipedia**，并支持在设置面板中用 `%s` 占位符添加或编辑查询源）；仅在点击右侧查询按钮时才会调用本地浏览器（优先使用 Chrome）打开搜索结果。设置按钮位于浮窗首页左下角（与底部快捷键提示同高），索引刷新按钮位于设置面板中。

右键点击搜索结果或按 **Shift+F10**，可重命名笔记、移到现有文件夹或删除。确认删除后，文件会移入仓库的 `.trash` 目录。这些操作保留文件内容，其他笔记中的链接不会自动改写。

新建笔记时可在搜索框下方填写 **Aliases**（别名）、**Description**（描述）和 **Categories**（分类）。多个别名或分类用中英文逗号分隔。分类候选优先显示当前仓库的常用分类，也可搜索其他笔记名。点击候选，或用上下方向键选择后按 Enter 确认。分类会保存为 `[[双链]]`，留空的字段不会写入笔记。

```bash
# 显示浮窗并立即交还终端（Git Bash 也可直接运行 cnx-float.exe）
cnx-float

# 调试时让终端等待浮窗退出
cnx-float --foreground
```

在 Windows 上，点击右上角的 **×** 可隐藏浮窗并保留搜索内容。浮窗在显示和隐藏时都不会出现在任务栏上。可用全局快捷键（默认 `Alt+Space`）或系统托盘图标重新打开。

安装版默认在后台运行，无需在命令末尾加 `&`。再次运行会唤起已有窗口。要完全退出，请在托盘菜单中选择 **Quit**。调试构建默认在前台运行，可用 `--background` 切换到后台。

## 验证

```bash
# 核心引擎与 CLI
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked -p cnx-cli
cargo run --release --locked -p cnx-core --example bench_1000

# 使用已安装 Ruby 依赖的本地 Jekyll Obsidian 仓库运行同一组测试用例
BUNDLE_GEMFILE=.references/jekyll-obsidian/website/Gemfile bundle exec ruby fixtures/conformance/jekyll_obsidian_test.rb

# Tauri v2 桌面浮窗（apps/cnx-float）
pnpm --dir apps/cnx-float build
pnpm --dir apps/cnx-float test
cargo test --manifest-path apps/cnx-float/src-tauri/Cargo.toml --locked

# Windows PowerToys Command Palette (.NET 9 SDK)
dotnet test extensions/cnx-cmdpal/CnxCmdPal.Tests/CnxCmdPal.Tests.csproj -c Release -p:Platform=x64 -p:GenerateAppxPackageOnBuild=false
pwsh ./extensions/cnx-cmdpal/scripts/build-msix.ps1 -Platform x64 -Configuration Release
```

浮窗直接通过 DOM 渲染预览。核心库仅在启用 `html-renderer` 特性时编译 HTML 渲染器，工作区测试会覆盖该特性。

CI 在共享运行器上执行基准冒烟测试。在专用硬件上设置 `CNX_STRICT_BENCH=1` 可启用严格的 p95 耗时检查。

## 许可证

MIT
