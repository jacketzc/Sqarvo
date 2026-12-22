# Linux 宣传采集与本机测量

## 复现

使用 [Linux 隔离入口](../../tests/ui/linux/README.md) 准备依赖和测试环境。
把同一份优化构建的三个程序放在同一目录，设置绝对路径 `SQARVO_UI_BIN` 指向其中的
`sqarvo-desktop`，取消其他二进制路径覆盖。采集需要带 XCB 的 Python Pillow。
在仓库根运行以下命令，每次运行使用独立的 Xvfb、D-Bus、Secret Service、HOME 和合成数据。
这些探针仅供手动执行，不参与常规 pytest 发现或性能门禁。

```sh
just ui-test-env
python3 -B -m unittest discover -s tools/demo -v
SQARVO_UI_DEMO=1 scripts/run-ui-tests-isolated.sh tests/ui/linux/demo_probe.py
SQARVO_UI_DEMO=1 scripts/run-ui-tests-isolated.sh tests/ui/linux/benchmark_probe.py
SQARVO_UI_DEMO=1 scripts/run-ui-tests-isolated.sh tests/ui/linux/distribution_probe.py
```

入口打印本次结果目录。宣传采集只在明确需要截图时运行。S01 主窗口、S02 SQL、
S03 多库档案、S04 表设计、S05 待提交编辑、S06 Inspector DDL、S07 MCP 管理、S08 保存查询
使用 `sNN-en-{dark,light}.png`，另有 S01、S02、S04 的 zh 版。
S03 只连接 SQLite，其余为未连接的合成档案。S07 保持 MCP 数据访问关闭。
[截图库](../../docs/assets/screenshots/) 中这 22 张原始 PNG 的视觉与隐私均需人工确认。
双目录探针只检查同一版本的副本，跨版本切换前先退出原应用。

## B01–B08 实测

2026-12-22，Ubuntu 26.04.1 x86_64，Intel Core Ultra 7 270K Plus，物理内存可见 61 GiB。
使用公开 DEB 0.2.3.5.1 的 Release 程序，来源 `db1e4b2791bd6a83e03593c3d0c4913a50ed5cda`，
DEB SHA-256 为 `bacc7586bee68d04210d36835c585c0c76e755b7499bf9e956aa23ab1b2bf76a`。
X11 / Xvfb 1920×1280、Openbox、Cairo、默认密度，用户 scope CPU 配额 200%，
内存 high / max 为 3 / 5 GiB，无 I/O 权重。桌面通过 AT-SPI 驱动，使用固定种子
Northwind Commerce。连续五轮各场景取中位数，原始记录见结果目录 samples.json，
汇总见 median.json。宿主有其他任务，未清内核页缓存，不能推算原生 Wayland 上的启动速度。

| 场景 | 时间 | PSS (KiB) | RSS (KiB) |
|---|---:|---:|---:|
| B01 新临时配置首次启动 | 298.9 ms | — | — |
| B02 正常关闭后复用同一配置重启 | 282.9 ms | — | — |
| B03 重启后无连接空闲 | — | 88,110 | 191,424 |
| B04 已连接 SQLite | — | 124,704 | 233,692 |
| B05 五张数据表 | — | 203,770 | 310,584 |
| B06 读完 10,000 行，记录采样峰值 | 4,382.8 ms | 171,895 | 282,580 |
| B07 十个未绑定查询编辑器 | — | 120,607 | 224,968 |
| B08 关闭这十个标签后空闲 | — | 123,425 | 227,764 |

启动计时从调用测试启动器到主窗口连接按钮可用，包含自动化观察延迟。空闲样本在就绪
3 秒后读取。B05 为 customers、products、categories、orders、payments。
B07 使用独立实例，不占用十个数据库会话，产品限制为八个独立会话。
B06 从触发执行 `SELECT * FROM orders ORDER BY id` 到首行单元格可访问为
487.5 ms，持续滚动到底部直至客户端报告读完 10,000 行。包含渲染、轮询和滚动成本。
每次读取 /proc 的 smaps_rollup 后等待 50 ms 再采样，峰值可能遗漏更短暂的波动。
统计桌面及子进程中的伴生后端和实际启动的 MCP，五轮均未启动 MCP。排除数据库服务器、
显示服务和测试器，RSS 可能重复统计共享页。
