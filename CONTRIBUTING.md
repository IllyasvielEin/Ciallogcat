# 参与开发

使用当前 Rust stable 工具链，构建依赖见 [README](README.md)。仓库保留 `Cargo.lock`，常规构建使用 `--locked`；更新依赖时一并提交锁文件。

workspace 包：根目录 `ciallogcat` 为 GUI；`crates/cli` 为独立版本的 CLI；`crates/core` 为内部共享库（Rust crate 名仍为 `ciallogcat`）。manifest 显式引用现有 `src/` 和 `tests/`，源码与资源路径保持稳定；共用根目录 Cargo.lock 和 target。发布单个组件时只修改该组件版本，见[发布指南](docs/release.md)。

修改 CLI 查询时，运行 `cargo test-query` 快速检查查询、文档、文本输出及 Agent 契约。
它只展开相关的 Cargo 测试目标，成功用例显示为点，失败仍有完整诊断。
可追加用例名，例如 `cargo test-query unresolved`。采集、设备和核心库改动需另跑对应测试。

提交前运行：

```bash
cargo fmt --all --check
cargo test --locked --workspace --all-targets
cargo test --locked -p ciallogcat-cli -p ciallogcat-core --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p ciallogcat-cli -p ciallogcat-core --all-targets -- -D warnings
```

界面文案以简体中文原文为键写在 `tr!(…)` 中，并在 `locales/app.yml` 同时补充 `en` 与 `zh-CN`；`i18n` 测试会拒绝缺失或多余的条目，详见 [UI 设计与性能](docs/ui-review.md#界面语言)。

无显示器（如 WSL）查看界面：`cargo test --features ui-snapshot --bin ciallogcat ui_snapshots -- --ignored --nocapture`，PNG 输出到 `target/ui-snapshots/`，详见 [UI 设计与性能](docs/ui-review.md#离屏截图)。

Linux 上还应运行 fake ADB 协议自测与 CLI 打包契约测试（Python 3 标准库；DEB 归档检查需要 `dpkg-deb`）：

```bash
python3 -B tests/fixtures/test_fake_adb.py
python3 -B -m unittest discover -s examples -p 'test_*.py'
python3 -B -m unittest discover -s tools -p test_transport_benchmark.py
python3 -B -m unittest discover -s .github/scripts -p test_package_cli.py
python3 -B -m unittest discover -s .github/scripts -p 'test_release_*.py'
```

[Checks 工作流](.github/workflows/checks.yml) 在 Pull request、推送 main 和手动触发时运行三个作业：Linux headless 测试与 Clippy（含 Python 自测）、Linux GUI 行为测试与默认功能 Clippy，以及 Windows 默认功能测试与 Clippy、headless CLI 构建及冒烟检查。格式检查只在 Linux headless 作业运行一次。作业有独立超时，同一分支或 PR 的新检查取消旧检查；失败时保留已有的受控测试诊断文件七天。

需要反复改代码、用优化构建跑本地夹具时，执行
`cargo build --locked --profile iterate -p ciallogcat-cli`，产物在 `target/iterate/`。
该配置会单独缓存增量编译结果，关闭 LTO。正式性能对比和发版仍使用 `--release`。

发布前另运行 `cargo build --locked --release`。标签发布工作流继续构建 Linux 和 Windows 发行包，并验证 Ubuntu 24.04 DEB 的安装与卸载；日常 Checks 不打包或发布。修改采集、设备发现或图形窗口行为时，应注明验证的平台、ADB 版本及是否使用真机。完整 Python fake ADB 场景在 Linux 运行，共用原生 Rust fixture 覆盖 Linux/Windows 关键生命周期与二进制通道；CI 仍不能代替原生桌面交互、真机连接和 GPU 性能验证。

性能测量命令和限制见 [UI 设计与性能](docs/ui-review.md)。不要把合成 CPU 测量报告成实际帧率。

问题报告请包含操作步骤、预期与实际结果、系统及应用版本。附加日志或截图前请隐去设备序列号、账号、令牌和业务数据。PR 请说明具体行为变化与验证结果。

`src/` 为应用源码，`assets/fonts/` 为内置字体及其许可，`prototypes/` 为不参与构建的布局原型，`docs/` 为设计、验证与发布指南。临时截图、模拟 ADB、诊断报告和构建输出放在被忽略的 `target/` 下。

ADB 子进程插桩测试无需真机，运行方法、场景与隔离边界见 [ADB 测试说明](docs/adb-testing.md)。
