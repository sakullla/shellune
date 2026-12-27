# 界面简洁化：改动前后截图

目录名沿用开工时的编号，改动随 0.10.0 发布。

## 代表页面

英文、默认浅色、1120×720。改动前为 `314f4030`，改动后为 `4fb00c9d`。

| 页面 | 改动前 | 改动后 |
| --- | --- | --- |
| 主机 | ![改动前](before/home-hosts.webp) | ![改动后](after/home-hosts.webp) |
| 终端分屏与底栏 | ![改动前](before/terminal-split.webp) | ![改动后](after/terminal-split.webp) |
| 文件面板 | ![改动前](before/files-dual.webp) | ![改动后](after/files-dual.webp) |
| 隧道抽屉 | ![改动前](before/forwards-list.webp) | ![改动后](after/forwards-list.webp) |
| 监控侧栏 | ![改动前](before/monitor-side.webp) | ![改动后](after/monitor-side.webp) |
| 设置 | ![改动前](before/settings.webp) | ![改动后](after/settings.webp) |

## 改动前的完整基线

基线提交 `314f4030`（0.9.2）的界面，在任何代码改动之前拍摄。共 400 张：50 个场景 ×
深浅主题 × 中英文 × 1120×720 与 720×480，按 `<尺寸>-<语言>` 分目录。四轮均为
`status: ok`，计划与实拍都是 100 张，`failures` 为空，720×480 下没有拍摄失败的场景。

原图约 26MB，为避免仓库体积翻倍不提交，保存在本机工作流目录的
`evidence/screenshots/before`（该目录被 Git 忽略），可用下面的命令从基线提交重新生成。

场景列表见其中的 `*/capture-ui-manifest.json`。复现命令（逐个替换尺寸和语言）：

```text
cargo build --features ui-capture --bin shellune
shellune --ui-capture --theme both --language zh --viewport 1120x720 --only <场景,…> --out <目录>
```

- 画面为 macOS、2 倍像素，由隐藏窗口渲染，会话与数据均为内置样例，没有真实连接。
- 图片由截图工具的 PNG 转为无损 WebP 以控制体积，像素逐张核对一致。清单中的
  `file` 已改为 WebP 文件名，`bytes` 仍是原 PNG 的大小，`pixel_crc32` 仍然有效。
- `--viewport` 覆盖场景自带的尺寸，因此 `files-split` 等宽屏场景也按上述两种尺寸拍摄。

## 无法拍摄的内容

| 内容 | 原因 | 替代 |
| --- | --- | --- |
| 会话日志页、自动化页 | 截图工具没有对应场景 | 需先在 `src/app/capture/scenarios.rs` 增加场景 |
| 五个非默认主题预设 | 命令行没有主题预设参数 | `theme.rs` 的六预设对比度测试 |
| 任意页面的 90%、115% 文字缩放 | 命令行没有缩放参数，仅个别场景自带 | 布局测试 |
| 悬停、Tab 聚焦后的行操作 | 静态画面没有指针和按键 | 组件测试；设计清单页画出悬停底色 |
| Windows、Linux 外观 | 只在 macOS 拍摄 | CI 行为测试 |

## T1 前后的文字对比度

按 `theme.rs` 的色值计算（WCAG，单位 :1）。

侧栏选中项的计数与「已锁定」：改动前为 `ACCENT_ON_TINT`/`ACCENT_TINT`，改动后为
`TEXT_PRIMARY`/`SURFACE_SELECTED`（叠在 `CHROME` 上）。`TEXT_SECONDARY` 在 Tokyo Night
和 Catppuccin Latte 中低于改动前，因此没有采用。

| 配色 | 改动前 | 改动后 | 若用 `TEXT_SECONDARY` |
| --- | --- | --- | --- |
| 默认深色 | 8.79 | 12.31 | 9.17 |
| 默认浅色 | 7.35 | 13.43 | 8.10 |
| Obsidian | 9.50 | 13.57 | 10.25 |
| Warm Paper | 7.77 | 13.45 | 8.19 |
| Tokyo Night | 8.83 | 11.32 | 8.61 |
| Catppuccin Mocha | 8.58 | 10.71 | 8.62 |
| Catppuccin Latte | 8.01 | 11.61 | 7.34 |

搜索框占位文字：两类搜索框现在共用一种底色，深色配色为 `CANVAS`，浅色配色为 `CARD`，
因此都不低于改动前。A 类是自带搜索图标的 `TextField`
（设置、文件、密码库、监控、笔记、AI 等），改动前就是 `CANVAS`；B 类是
`components::search_field`（主机页、标签列表、快捷命令选择器），改动前是 `CARD`。

| 配色 | A 类 前 → 后 | B 类 前 → 后 |
| --- | --- | --- |
| 默认深色 | 5.00 → 5.00 | 4.33 → 5.00 |
| 默认浅色 | 3.76 → 3.86 | 3.86 → 3.86 |
| Obsidian | 4.72 → 4.72 | 4.45 → 4.72 |
| Warm Paper | 3.90 → 4.13 | 4.13 → 4.13 |
| Tokyo Night | 4.87 → 4.87 | 4.63 → 4.87 |
| Catppuccin Mocha | 5.00 → 5.00 | 4.67 → 5.00 |
| Catppuccin Latte | 3.65 → 4.13 | 4.13 → 4.13 |
