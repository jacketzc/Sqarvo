# ADR 0057：Linux 分发共用构建，按渠道验收

## 背景与备选方案

Ubuntu 26.04 amd64 已有 DEB、Nightly 和基于标签的来源门禁。新增可解压运行的
x86_64 tar 和 Arch 二进制包，要求三个程序的版本、来源和实际字节可追溯。
从 DEB 解包生成 tar 会把 Debian 工具故障传给其他渠道。按发行版分别编译可以
适应不同 ABI，但每次发布都要增加一套二进制来源证明和回归验证。

## 决定与理由

在 Ubuntu 上锁定两个 Cargo 工作区并各编译一次。共用程序、构建信息、桌面入口、
MetaInfo 和图标，封存其摘要及动态库和符号版本记录。正式标签沿用远端对象、
发布说明和完整 UI 门禁检查。DEB 和 tar 从同一暂存目录分别打包并核对公共文件。
两者各有 SHA-256、候选清单和 GitHub Artifact Attestation。Nightly 只发 DEB。

Arch 仅维护 sqarvo-bin。先验证本地 tar，正式发布后对固定版本下载地址复核相同字节，
由模板生成投递文件，人工审核和投递。CI 无 AUR 写权限。三个程序同包、同目录，
保留系统 GTK、libadwaita、GtkSourceView、glibc、unixODBC 和 Secret Service，
沿用 bundled SQLite。微软驱动由用户另装。应用身份、单实例、用户配置、凭据、
日志与 MCP 授权语义不变，包管理操作不触碰用户数据。

## 权衡与重新评估

公共构建、来源或产品门禁失败须阻止全部相关正式资产。单渠道故障只暂停该渠道
及其下游，tar 失败同时暂停 Arch。相同版本名不替换已发布字节。Arch 滚动升级
可能带来 ABI 变化，须分别取得容器、干净 chroot 和 GNOME Wayland 虚拟机证据，
通过后再承诺支持。出现真实库或符号冲突时重新评估独立编译或源码分发。
具体操作见 [Linux 打包](../../packaging/linux/README.md)。
