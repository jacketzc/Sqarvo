# Windows 编辑器依赖

W1.2 为 W1.5 提供 Scintilla 5.6.9 和 Lexilla 5.5.5 的 x64 Release 构建输入。两者分别生成 DLL，Lexilla 构建时使用同级 Scintilla 源码包的公开头文件。

| 源码包 | 固定来源 | SHA-256 |
| --- | --- | --- |
| Scintilla 5.6.9 | [scintilla569.zip](https://www.scintilla.org/scintilla569.zip) | `FDDC637AFA6E3A9205A5AD67C777D711A921ED2797D792F3034010C1BE1539D6` |
| Lexilla 5.5.5 | [lexilla555.zip](https://www.scintilla.org/lexilla555.zip) | `713ADA097B7DA0594638E2C5723D8DEA486653C23EC2E0C12631DF7E5B7F0991` |

PoC 的 `build/audit-editors` 两个本地 ZIP 与交接包 `references/POC-REPORT.md` 的散列一致。包内下载说明列出上述 URL，`version.txt` 分别为 `569` 和 `555`。离线交叉核对覆盖了本地文件与历史记录，上游下载来源尚未独立验证。两份包内 `License.txt` 均为 Neil Hodgson 1998–2021 的许可文本，允许使用、复制、修改和分发，要求在副本保留版权声明，在随附文档保留版权及许可声明。分发时保留构建输出中的两份原文。

## 离线构建

使用已安装的 VS 2022 Build Tools 17.14、MSVC v143 14.44.35207 和 Windows SDK 10.0.26100.0。在 x64 Native Tools 命令提示符中，从仓库根目录运行下列命令。若要显式选择工具链，可从普通命令提示符调用 Build Tools 安装目录下的 `VC\Auxiliary\Build\vcvars64.bat 10.0.26100.0 -vcvars_ver=14.44`。

```powershell
powershell.exe -NoProfile -File frontend/windows/tools/build-editor-libs.ps1 -ArchiveDirectory 'C:\path\to\local-zips' -IntermediateDirectory build/w1-editor-x64
```

中间目录须是仓库根目录 `build/` 的全新直接子目录。每次重试使用新目录。脚本复制两个本地 ZIP 并验证固定散列，再解压到同级源码目录。只核对散列、包内版本和许可文件时可加 `-VerifyOnly`，无需初始化编译环境。

构建复用 PoC 日志 `artifacts/audit-scintilla-build-2.log` 与 `artifacts/audit-lexilla-build-2.log` 中的上游步骤。脚本向 INCLUDE 补入 SDK 的 `winrt` 目录（包含 `wrl.h`），依次在 `scintilla/win32` 和 `lexilla/src` 执行 `nmake /f scintilla.mak all` 和 `nmake /f lexilla.mak all`。两次 NMake 串行运行，MSVC 编译并发限定为 2。PoC x64 编译器日志记录了 19.44.35230，成功构建的 DLL 历史大小分别为 1,054,208 和 1,383,936 字节。复现依据为固定源码和工具链及构建步骤，产物大小和字节内容可随构建环境变化。

成功后，`out/bin/` 提供 `Scintilla.dll` 和 `lexilla.dll`，脚本用 DUMPBIN 核验两者的 x64 PE 标头。`out/include/{scintilla,lexilla}/` 提供各自的头文件目录，`out/licenses/{scintilla,lexilla}.txt` 提供原始许可。编译中间文件、ZIP 和产物均留在指定目录。W1.5 验证控件宿主及交互，W5 核查实际发行闭包和许可。
