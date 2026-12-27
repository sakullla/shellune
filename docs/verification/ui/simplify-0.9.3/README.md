# 界面简洁化：改动前后截图

## before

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
