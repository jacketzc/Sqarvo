# ADR 0044 — Linux 原生 SQL 编辑器采用 GtkSourceView 5

状态：已接受（第三批 D11.1，S17 技术验证）

## 背景

SQL 工作区需要逻辑行号、括号匹配、多行缩进、局部编辑历史及方言高亮，同时保留
GTK 的文本输入、可访问性、选区和编辑菜单。查询页会执行缓冲区原文。布局、查询绑定、
会话与执行策略已有稳定的产品接线。

## 决策

Linux 采用 GtkSourceView 5，锁定 MIT 许可的 Rust 绑定 `sourceview5` 与
`sourceview5-sys` 0.11.3，沿用现有 gtk4 0.11 版本线。GtkSourceView 由发行版包动态提供，
基础 API 支持稳定版 5.0。Debian 包用 ELF 依赖扫描检测符号并保留实际更高的运行下界。
前端声明的 Rust 最低版本以锁定的 Linux 依赖图为准，目前为 1.92。
[Rust 绑定清单](https://docs.rs/crate/sourceview5/0.11.3/source/Cargo.toml) ·
[原生控件 API](https://gnome.pages.gitlab.gnome.org/gtksourceview/gtksourceview5/class.View.html)

公共组件分为 Query、View、ReadOnly。实例独立持有缓冲区、配置和编辑历史。S19 在
查询页正式使用 Query。View 与 ReadOnly 的其他产品接线归后续阶段。文本操作使用
GTK 的字符位置。高亮基于安装的语言定义，已绑定的方言身份由真实驱动单独提供。
GTK/libadwaita 的主题状态选择 GtkSourceView 的原生深浅方案。

## 取舍与复核

扩展 GtkTextView 需要在应用中维护边栏、括号匹配和高亮，增大编辑、撤销和可访问性
的同步成本。GtkSourceView 保留 GtkTextView 原生交互，需验证发行版库和原生快捷键。
多行反缩进经项目的隔离 GTK 验证选择显式调用原生范围操作。发行版矩阵、依赖许可、
IME、可访问性或原生控件维护情况出现变化时重新评估。后续语法分析另行验证方言能力，
查询执行仍由现有会话和服务端契约处理。
