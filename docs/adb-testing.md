# ADB 子进程插桩测试

在仓库根目录使用 Rust stable 和 Python 3。默认测试只驱动隔离的模拟程序。
以下命令覆盖无界面的库、CLI、桌面应用与跨平台子进程。

```sh
python3 -B tests/fixtures/test_fake_adb.py
cargo test --locked -p ciallogcat-cli --test native_adb_integration
cargo test --locked -p ciallogcat-core -p ciallogcat-cli --all-targets
cargo tree --locked -p ciallogcat-cli -e normal
cargo fmt --all --check
cargo test --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo build --locked --release
```

## 隔离与覆盖

- `tests/fixtures/fake_adb.py` 校验设备选择、历史范围、缓冲区与诊断命令。
  每个测试控制自己的场景、轨迹和生命周期。看门狗限制挂起时间。
- `tests/fixtures/native_fake_adb.rs` 由集成测试使用 rustc 编译到独立目录。
  Linux 和 Windows 均启动真实子进程，验证带空格路径、Unicode、无效 UTF-8、
  无换行末行、标准错误、快照正常结束、后台空闲与突发写入时的停止排空。
- `tests/v2_agent_cli_contract.rs` 调用实际二进制，检查参数、序号、游标、
  跨进程诊断、输出体积和索引等价性。`tests/query_integration.rs` 另测索引发布
  早于会话状态时的可见范围，以及索引失效后的回退。
- 设备授权、厂商命令差异、USB 拔插、日志丢失与实际系统剪贴板仍需独立验证。
  如要复现采集吞吐，可运行 `python3 -B tools/transport-benchmark.py --help`。

## Linux 原生窗口启动烟测

Linux GUI CI 另外运行 [native-gui-smoke.py](../tools/native-gui-smoke.py)，使用
Xvfb 的独立 DISPLAY 和软件渲染启动实际 GUI 可执行文件。该脚本仅依赖 Python
标准库与 ctypes X11；不执行键鼠操作，也不触碰已有用户窗口。

```bash
cargo build --locked --bin ciallogcat
xvfb-run -a env WINIT_UNIX_BACKEND=x11 LIBGL_ALWAYS_SOFTWARE=1 \
  python3 -B tools/native-gui-smoke.py --binary target/debug/ciallogcat
```

CI 安装 xvfb、xauth、libgl1-mesa-dri、mesa-vulkan-drivers 和已有 GUI 开发库，
包括 libxkbcommon-x11-dev。烟测给自己的 GUI 子进程配置独立临时目录和
`no_devices` fake ADB，在 15 秒启动期限内检查 `_NET_WM_PID` 精确匹配该
子进程、窗口处于 mapped/viewable 状态且尺寸非零，并确认短暂持续存活。
结束时只 terminate/kill 并 wait 自己启动的 GUI。成功或失败的 stderr、stdout、
fake ADB 轨迹和 result.json 保留在 `target/native-gui-smoke/` 的独立运行目录；
CI 失败时上传这些工件。

这个测试能够捕获 `ldd` 看不到的运行时 `dlopen` 依赖缺失，例如
libxkbcommon-x11。deb 安装验证还断言包显式依赖 libxkbcommon-x11-0 且依赖已
安装。本地已分别验证有该库时窗口成功映射、缺库时烟测失败并保留 panic 诊断；
本地验证使用既有 X11 显示，CI 配置使用独立 Xvfb。

**窗口成功 mapped 只证明原生启动，不代表 GPU 呈现、输入法、剪贴板、Wayland、
Windows 或 Android 实机验收。** 控件行为仍由 GUI Harness 测试；系统交互与
设备测试继续使用各自的验收矩阵。

## 长流观测

`python3 tools/capture-soak.py --cli PATH --output-dir NEW_DIR --seconds 1800` 使用独立的有限合成源，采样 capture worker RSS、增量查询时延/读量，并在停止后逐条核对序号、文件尾和可见水位。`--adb PATH --serial SERIAL` 改用真实设备。报告明确区分两种来源，默认每秒 200 条的合成结果不能替代授权、拔插、重启或设备损失验收。

## 完整任务体验

[体验工具](../tools/experience-lab/README.md)提供本地依赖准备、私有 X11 桌面和场景控制。完整体验适合发布候选或交互变更后的验证；正常 CI 继续使用确定性回归和少量原生启动烟测。
