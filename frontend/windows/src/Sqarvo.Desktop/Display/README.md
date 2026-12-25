# W2.2 显示资源接入

由应用在 UI 线程创建一个实例，存活到退出。沿用原来的异步 DisplayReader，
用以下调用接替原有 ThemeMode 设置及两次字典合并，在创建首个窗口前完成。
服务不读写偏好、不建窗口、不接管菜单、重启或关闭守卫。

```csharp
// App.OnStartup，display 为应用字段
display = new DisplayService(this, preferences);
display.Changed += OnDisplayChanged;

// 菜单或命令
display.SetTheme("system");       // dark（默认）、light、system
display.SetLanguage("en");        // zh、en、system，当前进程内立即替换
bool applied = display.TrySetTier("comfortable"); // compact、comfortable、large
```

- `Preferences` 为内存选择，`Language` 为解析后的 zh/en，`EffectiveTheme` 为实际
  使用的 Fluent 模式。系统高对比度优先切到 system，退出后恢复选择。
  `HighContrast` 单独标识高对比度。显式切换参数用小写，未知主题或语言抛
  ArgumentOutOfRangeException，未知档或放不下时 TrySetTier 返回 false。
- `CanUseTier(tier)`、`MinimumWorkArea(tier)` 供菜单可用性与提示使用。启动或工作区
  缩小时逐级回退，最低保留 compact。默认使用 SystemParameters.WorkArea。
  多屏宿主用第三参数 `Func<Rect>` 提供当前显示器的逻辑工作区，在跨屏或 DPI
  变化后调用 `RefreshSystem()`。不要再乘系统缩放。Changed 后由窗口按实际档位
  更新最小尺寸、面板分配、菜单状态和非动态文案。服务监听系统设置变化，在
  Application.Exit 自动释放。提前结束时在 UI 线程调用 Dispose。
- 生成键直接用于 DynamicResource。文本如 `shell.menu.theme_section`，
  `shell.menu.tier_large`，`shell.toolbar_new_query`。按需读取模板用
  `display.Text(key, count)`，单数优先 `one.<key>`，缺失返回键名，命名参数由调用方填入。
  `display.language` 为可绑定到根元素 Language 的 XmlLanguage。
- 度量如 `font_ui`、`min_window_width`、`icon_button_height` 是 Double，
  `gap_sm_all` 是 Thickness，`layout_reference_window` 是 Size，`tier.id` 是字符串。
  `display.foreground`、`display.secondary`、`display.muted`、`display.disabled`、
  `display.border` 使用 Fluent / 系统画刷。`display.background` 和 `display.surface`
  分别映射到 `Surfaces.xaml` 的工作底和面板主题 token。系统高对比度下改用系统底色，
  `display.highContrast` 为 Boolean。`display.alwaysShowFocus` 跟随系统键盘提示设置和高对比度。
  工作区的定制按钮、标签与树项通过 `WorkspaceFocus.Track` 接入控件本地的键鼠状态，
  在现有边框或不参与命中的装饰层显示 `WorkspaceFocus.ShowCue`。Objects 以行为单位提示焦点。
  输入框和其他原生控件独立保留编辑与键盘行为。
  `workspace.gridLine` 只用于 Objects 分隔，普通主题沿用 Linux 网格的弱分隔，
  高对比度使用系统分隔画刷。
- 工作区标题、正文和说明分别使用 `workspace.title`、`workspace.body`、`workspace.secondary`。
  固定背景上的说明使用 `workspace.panelSecondary`（侧栏）与 `workspace.canvasSecondary`
  （中央工作区），按当前底色合成一次。搜索框等可变背景保留 `workspace.secondary`
  的原始透明度。系统高对比度直接使用系统文字色。
  活动标签和布局开关分别使用 `workspace.tabSelected`、`workspace.layoutSelected`。
  信息面板分段在 `workspace.segmentTrack` 上叠加 `workspace.segmentSelected`。
  三者选中前景使用 `workspace.onSelected`，高对比度切换为系统高亮色对。
- 主操作使用 `brand.primary`，当前对象种类使用 `display.accent` 与 `brand.onMid`。
  Objects 整行选择使用 `objects.selected` 和 `objects.onSelected`。
  连接列表与对象树分别判断 `IsKeyboardFocusWithin`。当前选中行在列表内有焦点时使用
  `display.accent` 与 `navigation.onActive`，移焦后使用 `navigation.inactive` 与
  `navigation.onInactive`。只有未选行使用 `navigation.hover` 与 `navigation.onHover`。
  高对比度优先系统资源。SQL 语义画刷由生成器读取原项目的深浅色方案。
- 图标用原始语义键绑定 Content，每次查找生成独立元素。图文按钮的图标槽可用
  `Content="{DynamicResource action.new_query}"`，父按钮的 AutomationProperties.Name
  和 ToolTip 分别绑定共享名称和提示。纯图标按钮可调用
  `display.BindIcon(button, "action.new_query", "shell.toolbar_new_query", "shell.tooltip_new_query")`。
  切换状态时重新绑定相应键，如 `layout.focus` 与 `layout.exit_focus`。

仓库根目录构建 x64 Release 的 Sqarvo.Desktop 后，用同一 SDK 运行
`./tests/ui/windows/display/check.ps1`。独立 STA 检查只加载产品程序集与 BAML，
不启动产品或打开窗口。系统通知通过合成输入验证。实机跨屏、Narrator 与外观另验。
