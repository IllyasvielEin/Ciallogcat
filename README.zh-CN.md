# Ciallogcat

使用 Rust 构建的 Android Logcat 查看器与无界面采集工具。

[English](README.md) | 简体中文

用桌面应用浏览实时日志或离线文件，或通过 CLI 在脚本和本地 Agent 中采集、查询日志。两者共用 Rust 核心，实时采集需要外部 ADB。桌面应用优先面向 Linux；发布打包支持 Linux 与 Windows x86_64。

- 实时显示时间、级别、PID/TID、进程名、Tag 和完整消息
- 桌面端按包名、最低级别与关键词筛选，支持正则表达式和区分大小写
- 保存筛选组合、复用关键词历史、选择多个 Logcat 缓冲区和手动选择设备
- 多行复制、键盘导航，以及浏览时暂停的自动跟随
- 深色/浅色主题、内置中英文字体和可调日志内存预算
- 独立的无界面 CLI，支持 JSONL 采集与有截止条件的本地后台会话
- 打开原生文件，另存保留日志或导出筛选快照，保留来源与稳定记录引用

## 目录

- [背景](#背景)
- [安装](#安装)
- [桌面端使用](#桌面端使用)
- [无界面 CLI](#无界面-cli)
- [配置](#配置)
- [文档](#文档)
- [平台状态](#平台状态)
- [维护者](#维护者)
- [参与贡献](#参与贡献)
- [许可证](#许可证)

## 背景

Ciallogcat 专注于 Android 应用调试。桌面应用 `ciallogcat` 通过 ADB 读取实时 Logcat，并在本地筛选。独立的 `ciallogcat-cli` 为脚本和 Agent 输出规范化 JSONL，无需打开窗口。

桌面应用可通过 **文件** 菜单或拖放打开 JSONL 文件，无需 ADB。文件视图只读；另存和筛选导出使用同一种原生文档格式。当前不支持多设备并排显示。界面支持英文与简体中文（**视图 → 设置… → 外观**）；新安装默认英文，从旧版本升级的设置保持中文；两种语言都保留惯用的技术字段名。文件功能见[使用说明](docs/file-workflow.md)。

## 安装

### ADB 依赖

安装 [Android SDK Platform-Tools](https://developer.android.com/tools/releases/platform-tools)，将 `adb` 加入 `PATH`，或使用已有的 Android SDK。**程序不内置 ADB。** 开启 USB 调试、连接 Android 设备并接受授权提示，然后检查连接：

```sh
adb devices
```

### 发布包

在 [GitHub Releases](https://github.com/IllyasvielEin/Ciallogcat/releases) 查看已发布的下载。当前源码定义了以下发布包；较早版本可能不含 CLI。下面的 `<TAG>` 代表实际版本标签，例如 `v1.0`，不是文件名中的字面内容。

- **桌面 GUI：** `ciallogcat-<TAG>-windows-x86_64.zip`、`ciallogcat-<TAG>-linux-x86_64.tar.gz` 或 `ciallogcat-<TAG>-linux-x86_64.deb`
- **无界面 CLI：** `ciallogcat-cli-<TAG>-windows-x86_64.zip` 或 `ciallogcat-cli-<TAG>-linux-x86_64.tar.gz`；Ubuntu 24.04 DEB：`ciallogcat-cli-<TAG>-linux-x86_64.deb`

每个压缩包或安装包都有 `.sha256` 校验文件。GUI 与 CLI 分开下载；CLI DEB 与 GUI DEB 独立，可以同时安装；没有独立的核心库下载包。

解压免安装包，运行 `ciallogcat` / `ciallogcat.exe` 启动桌面应用，或运行 `ciallogcat-cli` / `ciallogcat-cli.exe` 使用 CLI。在解压目录中，Linux 用 `./ciallogcat` 启动 GUI，Windows PowerShell 用 `.\ciallogcat.exe`。查看 CLI 帮助则分别使用 `./ciallogcat-cli --help` 或 `.\ciallogcat-cli.exe --help`。将该目录加入 `PATH` 后，即可使用下文不带路径的命令。

Ubuntu 24.04 用户可用 `sudo apt install ./<下载的文件名>.deb` 安装 GUI DEB，再从应用菜单启动 **Ciallogcat** 或运行 `ciallogcat`。ADB 是推荐依赖；已有 Android SDK 的用户可加上 `--no-install-recommends`。卸载使用 `sudo apt remove ciallogcat`，用户设置会保留。

CLI DEB 使用 `sudo apt install ./ciallogcat-cli-<TAG>-linux-x86_64.deb` 安装，运行 `ciallogcat-cli --help`，使用 `sudo apt remove ciallogcat-cli` 卸载。ADB 为推荐依赖，也可由 Android SDK Platform-Tools 提供。

Linux 发布包在 Ubuntu 24.04 x86_64 上构建，不保证兼容较旧发行版。**GUI** 需要 X11 或 Wayland 桌面、兼容的图形驱动和运行库；**CLI** 无需显示服务器、GPU 或 GUI 库。

### 从源码构建

安装当前 [Rust stable](https://rustup.rs/)（含 Cargo）和 Git。Windows 构建使用 MSVC 工具链、Visual Studio Build Tools 的“使用 C++ 的桌面开发”组件与 Windows SDK。Linux CLI 构建需要 C 链接器；GUI 还需要窗口系统开发库。Ubuntu / Debian 可安装以下 GUI 构建依赖：

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libudev-dev libx11-dev libxi-dev libxrandr-dev libxcursor-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libegl1-mesa-dev
```

克隆仓库，然后选择需要的前端：

```sh
git clone https://github.com/IllyasvielEin/Ciallogcat.git
cd Ciallogcat

# 运行桌面应用
cargo run --locked --release --bin ciallogcat

# 仅构建 CLI，不引入 GUI 依赖
cargo build --locked --release -p ciallogcat-cli
./target/release/ciallogcat-cli --help
```

只构建 GUI 而不启动可使用 `cargo build --locked --release --bin ciallogcat`。可执行文件位于 `target/release/`，Windows 下带 `.exe` 后缀。Rust 项目也可以使用独立的无 GUI [共享核心](docs/headless-core.md)包。GUI 与 CLI 分别管理版本，标签使用 `gui-v…` / `cli-v…`，见[发布指南](docs/release.md)。

## 桌面端使用

1. 启动 `ciallogcat`，连接并授权设备，在 **设备** 中手动选择；需要时点击“**刷新**”。选择可用设备后开始采集。
2. 选择或输入包名，设置最低级别并输入关键词。`.*` 切换正则表达式，**Aa** 切换大小写匹配。**筛选方案** 保存组合，关键词历史保留最近搜索。
3. 点击日志行查看完整消息。**Shift+点击** 连选，**Ctrl+点击** 增减选中行，**Ctrl+C** 复制。**Ctrl+F** 或 **/** 聚焦搜索。
4. 浏览或选择日志会暂停自动跟随，但不会停止采集。按 **Ctrl+End** 或点击“**回到最新**”恢复跟随。
5. 在 **视图 → 设置…**（**Ctrl+,**）调整界面语言、主题（可跟随系统）、行高、详情和日志内存预算。预算草稿仅在点击 **应用预算** 后生效。**F1** 查看全部快捷键。
6. **文件 → 打开日志**（Ctrl+O）读取已有 JSONL；**另存保留日志**（Ctrl+Shift+S）或**导出当前筛选结果**保存固定快照。当前使用路径输入与拖放，保存目标须为新文件。

一些实用细节：

- “**暂停采集**”停止采集并保留日志；“**开始采集**”恢复采集，不回补暂停期间的内容。“**断开**”还会取消设备选择。同一设备重连会保留日志；切换设备前会确认清空。
- 设备发现失败时保留上次成功列表与当前选择。快照中的离线或设备缺失不会单独停止仍在运行的日志流，“暂停”仍可使用。
- 实际日志流退出后按 1、2、4 秒最多重连三次；暂停或关闭会取消重连。重新采集须等待旧进程与输出排空确认，超过 5 秒未确认则报错并阻止新启动。
- 缓冲区默认 `main + system + crash`，修改后点击“**应用**”生效。可选从最近 N 条或指定设备时间开始跟随，也可只读取一次历史快照。
- 包名筛选包含 `com.example.app:sync` 等子进程与 app zygote `com.example.app_zygote`。进程名均为推测，并非已核实的身份：实时日志使用近期 `ps` 快照（查询失败或过期后不再使用，不回填历史行），另外根据同一日志流中 ActivityManager/AndroidRuntime 的生命周期记录（`Start proc` 至 `has died`）推断，可覆盖在两次采样之间启动即崩溃的短命进程。两种来源都未识别的行可能被该筛选隐藏，清除包名限制即可检查它们的日志。结构分隔行与未解析文本可在默认 Verbose 阈值下匹配消息条件；包名、Tag 或更严格的级别条件会排除这些没有日志元字段的记录，不将其计为未知进程。
- 正则无效时显示错误，修正后恢复结果。**清空视图** 确认后仅清除本地记录，不清除设备上的 Logcat 缓冲区。

### 内存保留

- 日志保留预算默认 **300 MiB**，可调为 **16–4096 MiB**，超限时删除最旧记录。这不是整个进程的内存上限。
- 单条输入行最多 **1 MiB**，截断会标注。完整日志复制有 **16 MiB UTF-8** 上限；选中内容过大时会提示错误，不改动剪贴板。

更多键盘导航、选择行为、内存计算方式和图形诊断说明见 [UI 指南](docs/ui-review.md)。

## 无界面 CLI

用 `ciallogcat-cli devices` 找到已授权设备，将示例里的 `DEVICE_SERIAL` 换成相应序列号。
离线查询无需 ADB，桌面端也能直接打开录制文件。

```sh
ciallogcat-cli capture --serial DEVICE_SERIAL --dump --output run.jsonl
ciallogcat-cli query --file run.jsonl --min-level E --fields seq,level,tag,message
ciallogcat-cli crashes --file run.jsonl --all --index
ciallogcat-cli context --file run.jsonl --seq 42 --before 8 --after 20
ciallogcat-cli get --file run.jsonl --seq 42
```

请用结果里的 `seq` 或事故分组的 `first_seq` 替换 `42`。`query` 默认返回最多 100 条预览。
按原条件传回 `next_cursor` 翻页。`--all --format text` 输出完整可读日志。
离线默认只读，重复检索时可用 `index --file run.jsonl` 建库并在后续查询加 `--index`。

实时调试用 `start --serial DEVICE_SERIAL` 创建私有会话。保存返回的绝对路径
`session_dir` 和动作前的 `mark`，操作后运行
`query --session-dir DIR --cursor MARK --wait-ms 1500 --query timeout`。
会话自动维护索引。完成后运行 `stop --session-dir DIR`，检查采集间断和写入状态。
默认最多采集 600 秒、1 GiB 或 1,000 万条。日志和索引可能含敏感信息，分享前请检查。

运行 `ciallogcat-cli skill` 查看 Agent 指南。另见 [CLI 参考](docs/cli.md)、
[Agent 查询](docs/agent-query.md) 和 [Python 示例](examples/README.md)。

## 配置

桌面设置、筛选组合与关键词历史保存在本地：

- Linux：`$XDG_CONFIG_HOME/ciallogcat/config.json`，未设置时为 `~/.config/ciallogcat/config.json`
- Windows：`%APPDATA%\Ciallogcat\config.json`

用 `CIALLOGCAT_CONFIG_DIR` 指定桌面配置目录。两个前端都支持用
`CIALLOGCAT_ADB` 指定 ADB，CLI 还接受 `--adb PATH`。
查询只需要读取日志或会话，不依赖桌面配置。版本切换后请重新取得游标。

## 文档

详细指南使用英文或中文：

- [文档索引](docs/README.md)
- [桌面交互与诊断](docs/ui-review.md)
- [CLI 命令与会话](docs/cli.md)
- [共享 Rust 核心](docs/headless-core.md)
- [Agent 查询、全文与上下文](docs/agent-query.md)
- [只读设备诊断](docs/device-diagnostics.md)
- [ADB 子进程测试与 mock](docs/adb-testing.md)
- [发布工作流与打包](docs/release.md)
- [贡献指南](CONTRIBUTING.md)
- [内置字体来源与许可](assets/fonts/README.md)

## 平台状态

发布任务面向 **Linux 和 Windows x86_64**。Linux fake-ADB 测试覆盖采集与会话生命周期；共用原生 Rust fixture 已接入 Windows CI。本地证据包含 Linux 实际运行和 Windows 交叉编译，托管 Windows 执行及真机行为仍需确认。这些测试不代表真机可靠性或长期稳定性已通过验证。

桌面端已在 Linux X11 与嵌套 Wayland 中使用模拟日志检查普通交互。已知限制包括测试中的 X11/XIM 中文候选框定位偏差、尚未完成的 Wayland 输入法验证，以及被合成器崩溃阻塞的嵌套 Weston 窗口缩放检查。Windows 整窗拖动可能卡顿。详见[验证说明](docs/ui-review.md#验证范围)。

## 维护者

[@IllyasvielEin](https://github.com/IllyasvielEin)

## 参与贡献

欢迎[提交 Issue](https://github.com/IllyasvielEin/Ciallogcat/issues) 或 Pull Request。问题报告要求与目录结构见 [CONTRIBUTING.md](CONTRIBUTING.md)。提交前运行：

```sh
cargo fmt --all --check
cargo test --locked --workspace
cargo test --locked -p ciallogcat-cli -p ciallogcat-core
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p ciallogcat-cli -p ciallogcat-core --all-targets -- -D warnings
cargo build --locked --release
cargo build --locked --release -p ciallogcat-cli
```

Mock ADB 测试在 Linux 上需要 Python 3，无需 Android 设备。详见[测试指南](docs/adb-testing.md)与 [CLI 验证指南](docs/cli.md#validation-and-packaging)。**Checks** 工作流在 Pull Request、推送 `main` 和手动触发时运行；Windows 采集与会话生命周期已配置原生 Rust fake-ADB fixture；本机交叉编译不等于 Windows 运行验证。原发布工作流仍仅在推送版本标签时运行。发布前请阅读[发布指南](docs/release.md)。

## 许可证

[MIT](LICENSE) © 2026 Ciallogcat contributors。

内置字体独立采用 [SIL Open Font License 1.1](assets/fonts/LICENSE-OFL.txt)。
