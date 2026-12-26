//! Markdown tests of the redesign: tables that scroll sideways and keep each column readable, and selection in the AI transcript (ADR-5).

use super::*;

/// The platform's copy chord.
fn copy_chord() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    }
}

/// A leaked selector, for `bounds_of`.
fn selector(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// The least and natural width of each column of the first table in `source`.
fn estimated_columns(
    source: &str,
    metrics: Metrics,
) -> Vec<crate::app::markdown::TableColumnWidth> {
    shellune_core::parse_markdown(source)
        .iter()
        .find_map(|block| match block {
            shellune_core::MdBlock::Table { headers, rows, .. } => {
                let cols = headers
                    .len()
                    .max(rows.iter().map(Vec::len).max().unwrap_or(0));
                Some(crate::app::markdown::table_column_widths(
                    headers, rows, cols, metrics,
                ))
            }
            _ => None,
        })
        .expect("the source holds a table")
}

/// Draws `source` (one table and nothing else) at `width` and checks that every cell
/// of its `rows` rows and `cols` columns is at least its column's least width, that
/// the cells of a column line up under its header, and that the whole table never
/// draws narrower than its columns ask for. Returns the table and its scroll viewport.
fn assert_table_columns_hold(
    cx: &mut VisualTestContext,
    view: &Entity<ShelluneView>,
    source: &str,
    width: f32,
    rows: usize,
    cols: usize,
) -> (gpui::Bounds<Pixels>, gpui::Bounds<Pixels>) {
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.show_labeled_markdown_probe_for_test(source, width, cx)
        });
    });
    redraw(cx);
    redraw(cx);
    let metrics = Metrics::new(cx.update(|_window, app| view.read(app).workspace().zoom()));
    let columns = estimated_columns(source, metrics);
    assert_eq!(columns.len(), cols);
    let table = bounds_of(cx, "probe.md.0.table");
    let viewport = bounds_of(cx, "probe.md.0.table_scroll");
    let least: Pixels = columns.iter().fold(px(0.0), |sum, col| sum + col.min);
    assert!(
        table.size.width + px(0.5) >= least,
        "the table is as wide as its columns ask: {table:?} < {least:?}"
    );
    let cjk_line = metrics.scale(4.0 * 12.0);
    for (col, column) in columns.iter().enumerate() {
        assert!(
            column.min >= cjk_line,
            "column {col} keeps four CJK characters on a line: {column:?}"
        );
        let header = bounds_of(cx, selector(format!("probe.md.0.th.{col}")));
        assert!(
            header.size.width + px(0.5) >= column.min,
            "header {col} is {:?}, below its least width {:?}",
            header.size.width,
            column.min
        );
        for row in 0..rows {
            let cell = bounds_of(cx, selector(format!("probe.md.0.tr.{row}.{col}")));
            assert!(
                cell.size.width + px(0.5) >= column.min,
                "cell {row}.{col} is {:?}, below its least width {:?}",
                cell.size.width,
                column.min
            );
            assert!(
                (cell.left() - header.left()).abs() < px(0.5)
                    && (cell.size.width - header.size.width).abs() < px(0.5),
                "cell {row}.{col} lines up under its header: {cell:?} vs {header:?}"
            );
        }
    }
    (table, viewport)
}

#[gpui::test]
fn chinese_tables_keep_each_column_readable_and_scroll_sideways_at_the_least_panel_width(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("markdown-ux-cjk-tables");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    let least = crate::app::view::SIDE_PANEL_MIN_WIDTH;

    // Four columns of Chinese, ten to thirty characters a cell: every column keeps
    // at least four characters a line, none is squeezed to one character a line.
    let four = "\
| 排名 | 占用目录说明 | 清理建议 | 风险说明 |\n\
| --- | --- | --- | --- |\n\
| 第一名的目录占用最多 | 容器镜像与构建缓存所在的目录占用了大部分空间 | 先确认没有正在运行的容器再清理悬空镜像 | 清理后重新拉取镜像需要较长时间 |\n\
| 第二名的目录占用次之 | 系统日志目录长期没有轮转导致文件越来越大 | 配置日志轮转并压缩旧的日志文件 | 删除前请确认审计要求允许 |\n";
    assert_table_columns_hold(cx, &view, four, least, 2, 4);

    // Three columns where one holds paths: the table grows past the panel and
    // scrolls sideways instead of breaking the path into slivers.
    let three = "\
| 排名 | 占用目录 | 清理建议 |\n\
| --- | --- | --- |\n\
| 第一名的目录占用最多 | /var/lib/docker/overlay2/cache | 先确认没有正在运行的容器再清理悬空镜像 |\n\
| 第二名的目录占用次之 | /var/log/journal/system | 配置日志轮转并压缩旧的日志文件以节省空间 |\n";
    let (table, viewport) = assert_table_columns_hold(cx, &view, three, least, 2, 3);
    assert!(
        table.size.width > viewport.size.width + px(1.0),
        "a table wider than its room overflows its scroll viewport: {table:?} in {viewport:?}"
    );
    let path_cell = bounds_of(cx, "probe.md.0.tr.0.1");
    let before = path_cell.left();
    cx.simulate_event(ScrollWheelEvent {
        position: viewport.center(),
        delta: ScrollDelta::Pixels(point(px(-80.0), px(0.0))),
        modifiers: Modifiers::default(),
        touch_phase: Default::default(),
    });
    redraw(cx);
    let after = bounds_of(cx, "probe.md.0.tr.0.1").left();
    assert!(
        after < before - px(1.0),
        "the table scrolls sideways: {before:?} -> {after:?}"
    );

    // A small table in a wide room stretches to fill it rather than leaving a gap.
    let small = "| 名称 | 状态 |\n| --- | --- |\n| 网关 | 正常 |\n";
    let (table, viewport) = assert_table_columns_hold(cx, &view, small, 480.0, 1, 2);
    assert!(
        (table.size.width - viewport.size.width).abs() < px(1.0),
        "a table narrower than its room fills it: {table:?} in {viewport:?}"
    );
}

#[gpui::test]
fn a_priority_table_keeps_its_key_compact_and_gives_the_actions_room(cx: &mut TestAppContext) {
    let dir = TempDir::new("markdown-ux-priority-table");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    let source = "\
| 优先级 | 操作 | 预期结果 |\n\
| --- | --- | --- |\n\
| P0 🔴 | 检查实时内存压力和换页频率 | 确认是否有瓶颈 |\n\
| P1 🟠 | 检查 Docker、虚拟机和本地服务 | 减少持续资源消耗 |\n";
    let (table, viewport) = assert_table_columns_hold(cx, &view, source, 760.0, 2, 3);
    let priority = bounds_of(cx, "probe.md.0.th.0");
    let action = bounds_of(cx, "probe.md.0.th.1");
    let result = bounds_of(cx, "probe.md.0.th.2");
    assert!(
        priority.size.width < table.size.width * 0.18,
        "{priority:?}"
    );
    assert!(action.size.width > result.size.width);
    assert!(result.size.width > priority.size.width);
    assert!((result.right() - viewport.right()).abs() < px(1.0));

    let short = "| 主机 | 状态 |\n| --- | --- |\n| 网关 | 正常 |\n";
    assert_table_columns_hold(cx, &view, short, 760.0, 1, 2);
    let name = bounds_of(cx, "probe.md.0.th.0");
    let state = bounds_of(cx, "probe.md.0.th.1");
    assert!((name.size.width - state.size.width).abs() < px(1.0));
}

#[test]
fn a_column_asks_for_its_longest_word_within_a_floor_and_a_cap() {
    let metrics = Metrics::new(Zoom::Regular);
    let source = "\
| a | 中文内容很长的一个单元格 | path | token |\n\
| --- | --- | --- | --- |\n\
| b | 短 | /var/log/nginx/error | aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa |\n";
    let columns = estimated_columns(source, metrics);
    assert_eq!(
        columns[0].min,
        px(72.0),
        "a one-letter column keeps the floor"
    );
    assert_eq!(
        columns[1].min,
        px(72.0),
        "four CJK characters a line fit inside the floor"
    );
    assert!(
        columns[2].min > px(150.0) && columns[2].min < px(220.0),
        "a path keeps its whole length: {:?}",
        columns[2]
    );
    assert_eq!(columns[3].min, px(220.0), "a run-on token stops at the cap");
    assert!(
        columns[1].natural > columns[1].min,
        "a long Chinese cell starts wider than its least width"
    );
    let compact = estimated_columns(source, Metrics::new(Zoom::Compact));
    assert!(
        compact[0].min < columns[0].min,
        "the widths follow the zoom"
    );
}

#[gpui::test]
fn a_reply_in_the_ai_transcript_selects_by_dragging_and_copies_while_the_composer_keeps_focus(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("markdown-ux-ai-drag-select");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    cx.run_until_parked();
    let reply = "Restart the nginx service only after the config check passes cleanly.";
    cx.update(|_window, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::User,
                "How do I restart nginx?",
                cx,
            );
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::Assistant,
                reply,
                cx,
            );
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    let composer = bounds_of(cx, "ai.composer");
    cx.simulate_click(
        point(composer.center().x, composer.top() + px(16.0)),
        Modifiers::default(),
    );
    cx.run_until_parked();
    assert!(
        cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)),
        "the composer holds the keyboard before the drag"
    );

    // Drag across the start of the reply.
    let text = bounds_of(cx, "ai.msg.1.md.0");
    let from = point(text.left() + px(1.0), text.top() + px(6.0));
    let to = point(text.left() + px(120.0), text.top() + px(6.0));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    let selected = cx
        .update(|_window, app| view.read(app).markdown_selection_for_test().selected_text())
        .expect("the drag selected part of the reply");
    assert!(
        selected.len() > 3 && reply.starts_with(&selected),
        "the drag selected the start of the reply: {selected:?}"
    );
    assert!(
        cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)),
        "selecting in the transcript leaves the keyboard in the composer"
    );

    // The copy chord copies the selection, not the (empty) composer.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("stale".to_owned()));
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some(selected)
    );
}

#[gpui::test]
fn table_rows_in_a_terminal_sidebar_use_the_height_of_the_wrapped_text(cx: &mut TestAppContext) {
    let dir = TempDir::new("markdown-table-row-height");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    let source = "\
| 主机 | 分区 | 已用比例 | 下一步 |\n\
| --- | --- | --- | --- |\n\
| build-01 构建服务器 | 根分区挂载在 /dev/nvme0n1p2 | 百分之九十二，接近告警阈值 | 今晚维护窗口内清理构建缓存并扩容 |\n\
| api-02 接口服务器 | 数据分区挂载在 /data | 百分之七十八，仍有余量 | 下周复查日志轮转策略是否生效 |";
    for width in [336.0, 760.0, 380.0] {
        let (table, _) = assert_table_columns_hold(cx, &view, source, width, 2, 4);
        let header = bounds_of(cx, "probe.md.0.th.2");
        let first = bounds_of(cx, "probe.md.0.tr.0.2");
        let second = bounds_of(cx, "probe.md.0.tr.1.2");
        assert!(first.size.height >= header.size.height);
        assert!(second.size.height >= header.size.height);
        // An extra layout between a flex cell and its text previously measured one
        // character per line even when the rendered row was only four lines tall.
        for row in [first, second] {
            assert!(
                row.size.height < header.size.height * 4.5,
                "excess space at width {width}: {row:?} after {header:?}"
            );
        }
        assert!((table.bottom() - second.bottom()).abs() <= px(1.0));
        assert!(first.bottom() <= second.top() + px(0.5));
    }
}

#[gpui::test]
async fn a_chat_table_opens_without_moving_the_transcript_or_sending_the_draft(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("ai-table-reader");
    let secrets = Arc::new(shellune_storage::MemorySecrets::new());
    seed_plain_ai_providers(&dir, &["Local"], "https://ai.example.invalid/v1");
    let (view, cx) = sync_window(cx, &dir, &secrets, Destination::Hosts);
    cx.simulate_resize(design_window());
    let table = "| Host | Command | Result |\n| :--- | :---: | ---: |\n| **web** | `one | two` | ok \\| pending |";
    let reply = format!("Here is the result.\n\n{table}\n\nNo changes were made.");
    cx.update(|_, app| {
        view.update(app, |view, cx| {
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::User,
                "Check the host",
                cx,
            );
            view.ai_push_history_for_test(
                "global",
                shellune_storage::AiMessageRole::Assistant,
                &reply,
                cx,
            );
            view.open_ai_panel(cx);
        });
    });
    cx.run_until_parked();
    let composer = bounds_of(cx, "ai.composer");
    cx.simulate_click(
        point(composer.center().x, composer.top() + px(16.0)),
        Modifiers::default(),
    );
    type_here(cx, "keep this question");
    let before = bounds_of(cx, "ai.msg.1.md.1.table");
    let clipboard = |cx: &mut VisualTestContext| {
        cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()))
    };
    click(cx, "ai.msg.1.md.1.table.copy");
    assert_eq!(clipboard(cx).as_deref(), Some(table));
    click(cx, "ai.msg.1.md.1.table.expand");
    assert!(cx.update(|_, app| view.read(app).has_blocking_modal_for_test(app)));
    assert!(!cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)));
    let dialog = bounds_of(cx, "table.reader");
    let header = bounds_of(cx, "table.reader.md.0.th.0");
    assert_inside_bounds(header, dialog, "expanded table header");
    assert_inside_bounds(
        bounds_of(cx, "table.reader.md.0.tr.0.2"),
        dialog,
        "final cell",
    );
    assert!(cx.debug_bounds("table.reader.md.0.table.expand").is_none());
    tap(cx, "enter");
    assert!(cx.debug_bounds("table.reader").is_some());
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("stale".to_owned()));
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    assert_eq!(clipboard(cx).as_deref(), Some(table));
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("stale".to_owned()));
    tap(cx, "tab");
    tap(cx, "enter");
    assert_eq!(clipboard(cx).as_deref(), Some(table));
    let cell = bounds_of(cx, "table.reader.md.0.tr.0.0");
    let metrics = Metrics::new(cx.update(|_, app| view.read(app).workspace().zoom()));
    let text_start = cell.left() + metrics.scale(theme::spacing::TIGHT);
    let from = point(text_start + px(1.0), cell.center().y);
    let to = point(cell.right() - px(5.0), cell.center().y);
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).markdown_selection_for_test().selected_text()),
        Some("web".to_owned())
    );
    cx.simulate_keystrokes(copy_chord());
    cx.run_until_parked();
    assert_eq!(clipboard(cx).as_deref(), Some("web"));
    click(cx, "table.reader.copy");
    assert_eq!(clipboard(cx).as_deref(), Some(table));
    tap(cx, "escape");
    redraw(cx);
    assert!(cx.debug_bounds("table.reader").is_none());
    assert_eq!(bounds_of(cx, "ai.msg.1.md.1.table"), before);
    assert!(cx.update(|window, app| view.read(app).ai_prompt_focused_for_test(window, app)));
    assert_eq!(
        cx.update(|_, app| view.read(app).ai_prompt_text_for_test(app))
            .as_deref(),
        Some("keep this question")
    );
    assert!(!cx.update(|_, app| view.read(app).markdown_selection_for_test().has_selection()));
}
