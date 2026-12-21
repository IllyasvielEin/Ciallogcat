# Agent 查询协议

在同一份原生 JSONL 或会话内用整数 `seq` 定位记录。引用证据时同时保存
`artifact_id`。筛选导出保留原序号，两个相邻记录的序号可能不连续。

## 从动作到证据

先用 `ciallogcat-cli devices` 确认设备处于 `device` 状态。以下 Bash 示例使用
`jq` 读取控制响应，由外部工具执行已授权的测试动作。

```sh
set -eu
start=$(ciallogcat-cli start --serial "$SERIAL" --duration-secs 120)
dir=$(jq -er .session_dir <<<"$start")
trap 'ciallogcat-cli stop --session-dir "$dir" >&2' EXIT
mark=$(jq -er .mark <<<"$start")

# 在此执行测试动作
ciallogcat-cli query --session-dir "$dir" --cursor "$mark" \
  --query=--timeout --wait-ms 1500 --limit 10
ciallogcat-cli crashes --session-dir "$dir" --cursor "$mark" \
  --package com.example.app --all
```

`start` 自动创建私有临时目录，显式指定的目录必须尚不存在。收到
`adb_process_started` 只表示 ADB 已启动。动作时间和日志到达主机的时间可能有偏差。
建议执行 `stop` 后再查一次尾部，并记录 `reason`、`shutdown`、
`discarded_entries` 和 `stream_interruptions`。停止超时后先查 `status`。
`stop --force` 只冻结已发布的前缀，无法保证后台进程已退出。

## 游标与边界

- 首次 `query` 默认为 snapshot，固定首个请求看到的上界。会话还支持
  `--mode tail`。下个动作前可运行 `query --session-dir DIR --start-at end`，
  将 `next_cursor` 用作新的起点。
- 初始 `mark` 可以给多个条件和命令复用。扫描后的普通游标绑定来源、命令、
  模式、筛选和时间窗口。遇到 `cursor_mismatch` 时，沿用原筛选或回到初始标记。
  文件已被替换时，核实来源后重新开始。
- 即便 `records` 为空，只要 `has_more` 为真就继续传 `--cursor`。循环应设总时限
  和页数上限。`complete` 仅表示抵达本次上界，`artifact_finalized` 区分已完成的
  整份文档与仍在写入或跳过了开头的证据。另查 `validation`、`scan` 与 `warnings`。
- 游标是短文本进度。不要把它当作鉴权凭据，也不要改写其中的字段。

## 收窄查询

```sh
ciallogcat-cli query --file run.jsonl --fields seq,level,tag,message --limit 20
ciallogcat-cli query --file run.jsonl --regex --query 'timeout|timed out' --ignore-case
ciallogcat-cli query --file run.jsonl --tag OkHttp --tag-exclude Noisy --min-level W
ciallogcat-cli query --file run.jsonl --since 5m --until 30s
ciallogcat-cli index --file run.jsonl
ciallogcat-cli crashes --file run.jsonl --all --index
```

默认按区分大小写的消息子串匹配。Tag 始终按区分大小写的子串匹配。
时间窗按主机接收时间左闭右开，年龄相对首个请求固定，也可使用带偏移的
RFC 3339。设备 threadtime 缺少年份和时区，无法据此还原绝对时间。
文本流用 `--format text --display-time both` 对照两种时钟。

离线默认只读。`index` 或第一次 `query/crashes --index` 可在同目录生成
`run.jsonl.idx`。后续查询也需传 `--index`。实时会话自动增量维护 `capture.idx`。
索引不适用、损坏或与文件不符时回退到扫描，实际使用情况见 `scan.indexed`。

## 还原事故

`crashes --all` 跨扫描边界合并 Java 栈、native 信号与 tombstone、系统进程
报告的 ANR。`--package` 在关联后过滤，其他行级筛选可能移除栈帧。
检查 `groups_truncated`，用 `first_seq`、`last_seq` 找到原文。包名归属是推测，
如有 `package_unresolved` 警告，请再按 PID、Tag 或无包名条件核查。

```sh
ciallogcat-cli context --file run.jsonl --seq 42 --before 8 --after 20
ciallogcat-cli get --file run.jsonl --seq 42
```

`context` 始终包含目标。`partial_before` 或 `partial_after` 表示一侧预算不足。
`--same-pid` 会滤掉跨进程证据，遇到 `cross_pid_tombstone` 时去掉它重查。
`get` 默认返回规范化记录，`--view stored` 返回原始记录行。依次拼接
`record_json_chunk`，按 `next_text_offset` 继续读取，最后再解析整条 JSON。
偏移按 UTF-8 字节计算。

查询预览默认最多 100 条。`--all --format jsonl` 将逐行结果写到 stdout，
摘要写到 stderr。失败时读取 stderr 最后一条 JSON 的 `error.code` 和
`error.hint`。完整选项和预算见 [CLI 指南](cli.md)，带有超时和清理逻辑的
示例见 [agent_capture.py](../examples/agent_capture.py)。
