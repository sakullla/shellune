//! Terms users know from other terminals, including common spellings in both languages.
use super::{Item, Locale};

pub(super) fn aliases(item: Item, locale: Locale) -> &'static str {
    match (item, locale) {
        (Item::Theme, Locale::Chinese) => {
            "主题 外观 深色 浅色 联动 预设 曜石黑 暖纸白 东京夜 摩卡 拿铁"
        }
        (Item::Theme, Locale::English) => {
            "theme appearance dark light preset obsidian warm paper tokyo night catppuccin mocha latte"
        }
        (Item::UiDensity, Locale::Chinese) => {
            "密度 界面密度 紧凑 标准 宽松 自动 缩放 dpi 适配 布局"
        }
        (Item::UiDensity, Locale::English) => {
            "density interface density compact regular comfortable auto dpi adaptive layout"
        }
        (Item::TextSize, Locale::Chinese) => {
            "字号 字体 字体大小 缩放 界面缩放 4k hidpi 90% 100% 115% 125% 135% 150%"
        }
        (Item::TextSize, Locale::English) => {
            "font size text size zoom scale 4k hidpi 90% 100% 115% 125% 135% 150%"
        }
        (Item::FontSize, Locale::Chinese) => "字号 字体 字体大小",
        (Item::FontSize, Locale::English) => "font size text size",
        (Item::TerminalPadding, Locale::Chinese) => "终端 内边距 边距 留白 紧凑 标准 宽松 网格",
        (Item::TerminalPadding, Locale::English) => {
            "terminal padding margin spacing compact regular relaxed grid"
        }
        (Item::FontFamily, Locale::Chinese) => {
            "字体 等宽 编程字体 本机字体 系统字体 nerd font cjk 回退"
        }
        (Item::FontFamily, Locale::English) => {
            "font family monospace nerd font cjk fallback installed system font"
        }
        (Item::FontLigatures, Locale::Chinese) => "连字 字体连字 排版 字体",
        (Item::FontLigatures, Locale::English) => "ligatures font ligatures typography -> != =>",
        (Item::LineHeight, Locale::Chinese) => "行高 行距",
        (Item::LineHeight, Locale::English) => "line height row spacing",
        (Item::Cursor, Locale::Chinese) => "光标 闪烁 块状 竖线 下划线",
        (Item::Cursor, Locale::English) => "cursor block beam underline blink",
        (Item::Scrollback, Locale::Chinese) => "回滚 缓冲 历史 行数",
        (Item::Scrollback, Locale::English) => "scrollback history buffer lines",
        (Item::Clipboard, Locale::Chinese) => "划词 复制 剪贴板 右键 粘贴",
        (Item::Clipboard, Locale::English) => "copy on select clipboard right click paste",
        (Item::Highlight, Locale::Chinese) => "高亮 自定义 关键词 正则 规则 颜色 导入 导出 语义色",
        (Item::Highlight, Locale::English) => {
            "highlight custom keyword regex rules color import export"
        }
        (Item::ShellIntegration, Locale::Chinese) => "集成 命令块 钩子 zsh bash fish powershell",
        (Item::ShellIntegration, Locale::English) => {
            "integration command blocks hooks osc 133 zsh bash fish powershell"
        }
        (Item::ExternalEditor, Locale::Chinese) => {
            "编辑器 外部编辑器 打开 路径 文件 链接 vscode code"
        }
        (Item::ExternalEditor, Locale::English) => {
            "editor external editor open path file link vscode code"
        }
        (Item::CommandHistory, Locale::Chinese) => "跨会话 命令历史 历史记录 浮层 面板 开关",
        (Item::CommandHistory, Locale::English) => {
            "cross-session command history modal overlay browser toggle"
        }
        (Item::InlineHistorySuggestions, Locale::Chinese) => {
            "行内 幽灵 历史建议 历史补全 提示 长度 范围 最小 最大"
        }
        (Item::InlineHistorySuggestions, Locale::English) => {
            "inline ghost history suggestion suggestions completion hint length min max bounds"
        }
        (Item::PathCompletion, Locale::Chinese) => {
            "异步 路径补全 自动补全 弹窗 提示 目录 文件 sftp"
        }
        (Item::PathCompletion, Locale::English) => {
            "async path completion popup ghost folder file sftp"
        }
        (Item::SessionLogs, Locale::Chinese) => {
            "会话日志 日志 录制 目录 存储 路径 格式 纯文本 原始 ansi"
        }
        (Item::SessionLogs, Locale::English) => {
            "session log logs recording directory folder path format plain raw ansi"
        }
        (Item::Scheme, Locale::Chinese) => {
            "主题 配色 catppuccin tokyo night dracula nord solarized gruvbox"
        }
        (Item::Scheme, Locale::English) => {
            "theme palette catppuccin tokyo night dracula nord solarized gruvbox"
        }
        (Item::Policy, Locale::Chinese) => "保活 超时 自动重连 ssh 安全策略 连接",
        (Item::Policy, Locale::English) => {
            "keepalive keep alive timeout reconnect ssh security profile"
        }
        (Item::Monitor, Locale::Chinese) => {
            "监控 系统监控 远程监控 本地监控 资源 进程 端口 监听 容器 docker podman 服务 systemd 刷新间隔 采样 底栏 遥测 胶囊"
        }
        (Item::Monitor, Locale::English) => {
            "monitor system remote local monitoring resources cpu memory disk network processes ports listening containers docker podman services systemd refresh interval telemetry status bar pill"
        }
        (Item::Modules, Locale::Chinese) => "模块 运维手册 笔记 runbook ai 助手",
        (Item::Modules, Locale::English) => "modules runbook runbooks notes ai assistant",
        (Item::AiProviders, Locale::Chinese) => "ai 模型 提供方 api key",
        (Item::AiRules, Locale::Chinese) => "ai 规则 提示词 快捷指令 斜杠",
        (Item::AiProviders, Locale::English) => "ai model provider api key",
        (Item::AiRules, Locale::English) => "ai rules prompt slash shortcuts",
        (Item::ToolPermissions, Locale::Chinese) => {
            "权限 授权 审批 允许 拒绝 命令 列表 ai mcp 工具"
        }
        (Item::ToolPermissions, Locale::English) => {
            "permissions authorization approval allow deny list command ai mcp tool policy"
        }
        (Item::TerminalLinkage, Locale::Chinese) => {
            "终端 联动 失败 命令 解释 修复 遮蔽 脱敏 密钥 隐私 ai"
        }
        (Item::TerminalLinkage, Locale::English) => {
            "terminal linkage failed command explain fix redact secrets privacy ai"
        }
        (Item::McpServer, Locale::Chinese) => {
            "本地 mcp 服务器 回环 令牌 端口 stdio http 审计 claude cursor zed codex"
        }
        (Item::McpServer, Locale::English) => {
            "local mcp server loopback localhost token port stdio http audit claude cursor zed codex"
        }
        (Item::ExternalMcp, Locale::Chinese) => {
            "外部 mcp 客户端 第三方 工具 服务 stdio streamable http 保险库"
        }
        (Item::ExternalMcp, Locale::English) => {
            "external mcp client clients servers third-party tools stdio streamable http vault"
        }
        (Item::Sync, Locale::Chinese) => "同步 webdav 云同步",
        (Item::Sync, Locale::English) => "sync webdav cloud",
        (Item::Language, _) => "language locale english chinese 中文 简体中文 英语 英文 语言",
        (Item::Motion, _) => "animation reduce motion 动画 动效 减少动态效果",
        (Item::OsIcons, _) => "os icon operating system 主机 系统 图标",
        (Item::HostSearchExact, _) => {
            "host search exact literal word pinyin initials clear 主机 搜索 精准 精确 字面 匹配 拼音 首字母 清除"
        }
        (Item::TabBehavior, _) => {
            "tab tabs window windows double click rename duplicate close hover switch delay restore startup discard ask keep 标签 窗口 双击 重命名 复制 关闭 悬停 切换 延迟 恢复 启动 保留 丢弃 询问"
        }
        (Item::DefaultShell, _) => {
            "shell program profile executable bash fish zsh powershell pwsh 本地 程序 配置文件 默认 启动"
        }
        (Item::Triggers, _) => "automation trigger regex match action 自动化 触发器 正则 匹配 规则",
        (Item::KeysAndPassword, _) => {
            "ssh credential identity vault password passphrase keychain private keys 密码 口令 凭据 密钥 私钥 钥匙串 保险库"
        }
        (Item::HostTrust, _) => {
            "ssh known hosts trust fingerprint host key 主机 密钥 指纹 信任 已知主机"
        }
        (Item::Lock, _) => {
            "lock unlock biometric touch id master password idle timeout 锁定 解锁 生物识别 指纹 主密码 自动锁"
        }
        (Item::BellNotice, _) => {
            "bell sound notification indicator notices 响铃 提醒 标签页 后台通知"
        }
        (Item::FinishedNotice, _) => {
            "command completed indicator notification notices 命令 完成 提醒 标签页 后台通知"
        }
        (Item::DesktopNotify, _) => {
            "notification desktop system alert notices 程序 桌面 通知 提醒 后台通知"
        }
        (Item::Shortcuts, _) => {
            "keyboard shortcut hotkey binding keymap rebind keys 快捷键 热键 键盘 绑定 改键"
        }
        (Item::HostsFile, _) => "hosts storage file location path 主机 文件 目录 位置 路径",
        (Item::Import, _) => "import openssh config ssh 导入 配置 主机",
        (Item::ExportBackup, _) => "export archive encrypted backup 导出 加密 备份",
        (Item::ImportBackup, _) => {
            "import restore archive encrypted backup 恢复 还原 导入 加密 备份"
        }
        (Item::Version, _) => "about release build version 关于 版本 构建",
        (Item::Update, _) => "update automatic check channel upgrade 更新 检查 自动 升级 频道",
    }
}
