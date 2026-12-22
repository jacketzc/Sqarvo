# Sqarvo 官网

在仓库根目录使用 Python 3.11+ 构建。默认离线预览展示没有正式资产时的提示。输出目录必须是新目录，避免混入旧文件。可用 `--out website/_site/preview` 指定其他新目录。

```sh
python3 -B website/test_site.py
node --check website/site.js
python3 scripts/check-readme-pair.py
python3 website/build.py
```

打开 `website/_site/index.html` 可查看静态站。网页只在浏览器本地存储语言和主题偏好。禁用存储时当前页仍可切换。首次按浏览器语言和系统主题显示，手动切换主题前跟随系统。复制命令需要浏览器剪贴板权限，失败时选中文本供手动复制。

- 官网仅使用 S01 主窗口和 S02 SQL。按语言和主题从 `docs/assets/screenshots/` 选择 `s01-zh-dark.png` 等文件，缺少中文时使用同主题英文，再回退到对应的 `linux-*.png`。只复制页面用到的资源，其他场景留在[截图库](../docs/assets/screenshots/)。
- [平台状态](../frontend/platforms.toml)变更时复核 Linux 下载范围和两份 README。官网不依赖部署路径或自有域名。
- 可选功能测试由具备 Python Playwright 和 Google Chrome 的隔离环境执行 `python3 -B website/browser_test.py`。可通过 `CHROME_BIN` 指定可执行文件。测试使用无头浏览器、独立上下文、拦截的本地请求、模拟剪贴板和合成发布数据。覆盖根路径和 `/Sqarvo/` 下的 320、390、768、1440 宽度，视觉效果另由人工确认。

## 发布数据与预览

`python3 website/build.py --live` 只读 GitHub 最新正式 Release 的元数据。按同一版本的包名、上传状态、非零大小和固定下载网址匹配 DEB、tar.gz 及配套 SHA-256 文件。缺少完整配对时不显示该包。工作流还会逐一发送 HTTPS HEAD 请求检查这些链接。元数据请求或校验失败会中断构建。此检查不验证实际下载字节或来源证明，正式上线前仍需按发布流程核对。

[Website 工作流](../.github/workflows/website.yml) 在相关 PR、main 变更和正式发布后生成预览。若发布未触发事件，可在 main 手动重建。部署默认关闭，仅在维护者授权后从 main 手动勾选 deploy，并按 GitHub Pages 环境规则审批。失败的构建不会触发部署。社区文案见[双语草稿](community.md)，发帖需另行授权。
