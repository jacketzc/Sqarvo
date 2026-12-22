# Northwind Commerce

在仓库根目录使用 Python 3 标准库生成独立的 SQLite 演示库。公司名、商品和交易均为合成数据，邮箱使用保留域名 `example.invalid`。工具不读取用户档案或连接配置。

```sh
python3 tools/demo/generate.py OUTPUT.sqlite
python3 -B -m unittest discover -s tools/demo -v
```

将 `OUTPUT.sqlite` 换成演示目录中的新文件路径，父目录须已存在、可写并支持硬链接。生成器在同目录完成建库和关闭连接后才创建目标文件。已有目标或同名 SQLite 辅助文件时会拒绝写入。需要恢复初始数据时，请换一个新文件名重新生成。测试会自行创建并清理临时库。

## 数据结构

固定种子为 `20261221`，快照时间为 UTC 2026-12-01 00:00:00。时间以 UTC 文本存储，金额用整数美分表示。同一 Python 和 SQLite 环境下重复运行可得到相同的结构和数据。完整建表语句和索引见 [generate.py](generate.py) 中的 `SCHEMA`。

| 表 | 行数 | 关联与用途 |
| --- | ---: | --- |
| `customers` | 500 | 商户及城市，部分商户的 `email` 为 NULL |
| `products` | 200 | 商品、SKU、分类和单价 |
| `categories` | 12 | 商品分类 |
| `orders` | 10,000 | 主键 `id`，关联商户与发货仓库 |
| `order_items` | 30,000 | 每单 1 至 5 种商品，以订单和商品为联合主键 |
| `payments` | 9,500 | 每笔已付款订单有一条等额付款记录 |
| `warehouses` | 5 | 各城市的仓库 |
| `inventory` | 1,000 | 每个仓库中每种商品的当前库存 |

订单总额为明细中数量与成交单价乘积之和，不另计运费和税费。10 笔待支付订单和 490 笔已取消订单没有付款记录。只有已发货和已送达订单填写 `shipped_at`。

## 查询

在隔离的演示环境中打开生成的数据库，逐条执行 [queries.sql](queries.sql) 中的只读查询。可按注释标题保存查询。

- **Recent orders** 返回最近 25 笔订单，包含客户、订单总额（`total_cents`，单位为美分）和发货时间。
- **Monthly sales by category** 按付款月份和商品分类统计销量及销售额。同一订单可计入多个分类，销售额按明细分摊。
- **Restock list** 列出库存低于 15 件的商品及仓库。
- **Awaiting payment** 按下单时间列出待付款订单。
