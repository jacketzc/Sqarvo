# 0058 Linux Snap 的凭据命名与打包

同一桌面会话的 Secret Service 不随 HOME 变化。仅改变配置目录会让两个安装
用相同的引用读写同一条目。单独维护一套后端又会令发布物分叉。

沿用 0012 的属性结构和系统密钥环。Linux 共用入口在 SNAP_NAME 为 sqarvo 时，
将 default、mcp-http、mcp-ddl 分别映射到 snap-default、snap-mcp-http、
snap-mcp-ddl。读取、轮换、撤销和删除都使用构造时选定的属性，不迁移或回读。
这能避免正常操作误覆盖，不提供对同一用户下其他程序的访问控制。

沿用 0057 的已验证 tar，通过 core26 的 GNOME 内容接口运行，strict 下手动连接
密钥环接口。只带 unixODBC 管理器及其依赖，不分发微软驱动。代价是用户要重新保存
密码，且 SQL Server 不在支持范围。若引入并行实例、凭据迁移或驱动分发，再评估边界。
