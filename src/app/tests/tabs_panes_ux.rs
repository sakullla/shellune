//! The command palette.

use super::*;

#[gpui::test]
async fn palette_never_runs_or_moves_a_result_while_choosing_an_ime_candidate(
    cx: &mut TestAppContext,
) {
    use gpui::EntityInputHandler as _;
    let (view, cx) = remote_view(cx);
    go(cx, crate::app::actions::OpenPalette);
    let first = cx.update(|_, app| view.read(app).palette_selected_title());
    assert!(first.is_some());
    cx.update(|window, app| {
        let field = view.read(app).palette_field().unwrap().clone();
        field.update(app, |field, cx| {
            field.replace_and_mark_text_in_range(None, "web", None, window, cx);
        });
    });
    cx.run_until_parked();
    // Marked text is rendered by the field but only enters the search
    // model after the platform commits the candidate.
    assert_eq!(
        cx.update(|_, app| view.read(app).palette_selected_title()),
        first
    );
    for key in ["down", "up", "tab", "enter", "shift-enter", "escape"] {
        press_key(cx, key);
        cx.update(|_, app| {
            let v = view.read(app);
            assert!(v.palette_open(), "{key} belongs to the input method");
            assert_eq!(v.palette_selected_title(), first, "{key}");
            assert!(v.open_tabs().is_empty(), "{key}");
        });
    }
    cx.update(|window, app| {
        let field = view.read(app).palette_field().unwrap().clone();
        field.update(app, |field, cx| {
            field.replace_text_in_range(None, "web", window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| view.read(app).palette_selected_title())
            .as_deref(),
        Some("web")
    );
}
