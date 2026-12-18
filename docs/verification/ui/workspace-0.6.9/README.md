# 主机、终端和 AI 工作区

以下截图来自 macOS 上的 GPUI 示例窗口。常规窗口使用中文、深色主题、1120 × 720 和 100% 字号。窄窗使用英文、浅色主题、720 × 480 和 115% 字号。图片保留 Retina 像素尺寸。示例主机、终端内容、审批请求和本机记录均为测试数据。

| 操作 | 常规窗口 | 窄窗 |
| --- | --- | --- |
| 查找主机 | [列表与分组](home-list.png) | [收起次要列](home-list-min.png) |
| 管理文件 | [文件与终端并排](files-split.png) | |
| 切换模型 | [侧栏](models.png) | [全宽面板](models-min.png) |
| 管理模型 | [模型与连接](ai-provider.png) | |
| 设置权限 | [逐项决定操作权限](permissions.png) | [长内容审批](mcp-approval-long-min.png) |
| 核对外部请求 | [MCP 命令审批](mcp-approval.png) | [紧凑审批](mcp-approval-min.png) |
| 手动记录 | [终端右键菜单](menu-terminal.png) · [记录中](recording.png) | |
| 查找本机记录 | [主机与时间](logs.png) · [输出预览](logs-preview.png) | [历史列表](logs-min.png) |

截图通过临时构建读取示例窗口的 Metal 帧。截图用的渲染代码仅在隔离目录使用。行为验证使用仓库中的 GPUI 测试、模拟连接、临时文件和本机模拟服务。

## 关键回归用例

- `a_host_recording_survives_model_switch_and_single_approval` 从搜索主机开始，通过终端右键菜单开启记录，切换对话模型，批准单条命令，停止记录并按地址找回输出。
- `host_edited_while_connected_only_resumes_the_new_endpoint` 核对修改已连接主机地址后切回会话的目标。
- `session_logs_fit_both_languages_themes_and_all_text_sizes` 覆盖主机名、地址、时间、格式和预览在两种窗口尺寸下的布局。
- `the_side_panel_model_trigger_cuts_the_provider_before_the_model` 验证输入区优先保留模型名，并能从同名模型中选择供应商。
- `long_ai_commands_copy_in_full_and_keep_the_decisions_visible` 验证多行命令复制、展开和键盘决策。
- `session_logs_can_be_found_from_home_previewed_and_forgotten_without_deleting_files` 从命令面板进入本机记录，并检查预览后移走文件时的错误提示。
- `host_files_skip_old_ssh_after_edit_and_only_open_for_the_requested_dial` 验证主机改址后文件浏览器使用新连接。
- `mcp_cancellation_before_dispatch_and_existing_drafts_prevent_writes` 验证用户取消或终端仍有草稿时不会提交命令。
