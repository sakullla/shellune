# AI, MCP and Runbook notes: before and after screenshots

Static hidden-window captures of the AI assistant, the MCP server page and approval
banner, and the Runbook notes. Every shot is drawn from an in-process fixture: no model,
provider, MCP client, listener, PTY or network endpoint is involved. A shot shows layout
and visual state. It is not evidence of streaming, approval timing, performance or
compatibility with real clients. Only the Windows DirectX readback path was used, with this
machine's fonts.

This is a minimal representative set, not a full matrix: one dark shot per meaningful
state in the regular window, and the smallest-window, largest-text, Chinese combination
for each surface. The light theme and the 90% and 115% text sizes are covered by GPUI
layout tests instead (see "Coverage").

`before-after-manifest.json` pairs every after shot with its before shot. It records the
CRC32 of both shots and, where no before shot exists, the reason.

## Directories

| Directory | Side | Source | What it holds |
| --- | --- | --- | --- |
| `baseline-en/` | before | T0 captures stored at commit `a45dd5c` | the 8 dark shots that pair with a kept after shot: `ai-empty`, `ai-provider`, `mcp-configuration`, `mcp-error`, `notes-empty`, `notes-master-detail`, `notes-dirty`, `notes-dangling` |
| `final-en/` | after | T6 tree | 13 states, dark, English, 1120×720, 100% text |
| `final-zh/` | after | T6 tree | 7 surfaces, dark, Chinese, 720×480, 115% text |

20 after shots and 8 before shots. No before shot was captured again in T6.

Commands used for the after side:

```text
cargo run --features ui-capture -- --ui-capture --out docs/verification/ui/ai-mcp-notes/final-en --theme dark --language en --size 1120x720 --only ai-empty,ai-long-reply,ai-scrolled-up,ai-failure,ai-provider,mcp-configuration,mcp-approval-long,mcp-error,notes-empty,notes-master-detail,notes-long-edit,notes-dirty,notes-dangling
cargo run --features ui-capture -- --ui-capture --out docs/verification/ui/ai-mcp-notes/final-zh --theme dark --language zh --size 720x480 --only ai-long-reply-narrow,ai-side-narrow,mcp-configuration-narrow,mcp-approval-long-narrow,notes-master-detail-narrow,notes-long-edit-narrow,notes-side-narrow
```

## Coverage

- Regular window (`final-en/`): AI empty, long reply, scrolled up with unseen text, failure
  with Retry, and the provider editor. MCP configuration, long approval (unfolded) and
  error. Notes empty library, master-detail, long edit, dirty draft and dangling scope.
- Combined case, Chinese at 115% in a 720×480 window (`final-zh/`): the AI dialog
  (`ai-long-reply-narrow`) and side panel (`ai-side-narrow`), MCP settings
  (`mcp-configuration-narrow`) and approval (`mcp-approval-long-narrow`), and the notes
  dialog (`notes-master-detail-narrow`, `notes-long-edit-narrow`) and side panel
  (`notes-side-narrow`).
- Light theme and text sizes, by GPUI layout tests in `src/app/tests.rs` (no screenshots):
  - `ai_mcp_and_notes_fit_the_regular_window_in_both_themes_at_every_text_size`: dark and
    light at 90, 100 and 115% in English and at 90 and 100% in Chinese, in the regular
    window, for the MCP settings card, a long unfolded approval, the AI dialog with a long
    reply and a note editor with a long body.
  - `the_ai_dialog_and_side_panel_fit_the_narrow_chinese_large_text_window`: AI dialog and
    side panel at 720×480, Chinese, 115%.
  - `mcp_long_note_approval_keeps_its_decision_footer_in_the_narrow_window` and
    `the_held_open_advanced_section_says_why_and_fits_the_narrow_large_text_window`: MCP
    approval and settings at 720×480, Chinese, 115%.
  - `the_folded_settings_item_picker_stays_one_row_and_shows_the_chosen_item`: the folded
    settings picker at 720×480 and 115%.
  - `the_note_editor_fields_stay_whole_in_the_narrow_large_text_window`,
    `a_short_note_editor_brings_the_focused_field_row_into_view` and
    `the_side_panel_editor_keeps_save_reachable_in_a_narrow_chinese_window`: note editor
    in the dialog and side panel at 720×480 and 115%, English and Chinese.
  - `a_dangling_note_keeps_its_title_and_the_search_whole`: the reader title, and the
    search, New note and filter rows spanning the notes dialog for a note with a long
    line, under the Unlinked and All filters.
  - `ai_mcp_and_notes_capture_fixtures_reach_their_real_view_states` (feature
    `ui-capture`): every fixture above reaches its view state, and the narrow ones keep
    their main actions in the window.

## Fixture notes

- `mcp-configuration` (after only): the fixture also opens the advanced port and token
  section. T4 folds that section by default, and the state did not exist at `a45dd5c`.
  Without it the after shot would hide the port and token controls. The fixture still asks
  for the stopped HTTP preview, which T4 hides while the server is stopped.
- `ai-scrolled-up` holds a frozen in-memory partial reply with no request or task behind
  it, read from the top of the transcript and marked unseen.
- `ai-failure` marks the last question failed in memory with a fixture HTTP 503 reason.
  Nothing was sent.
- `mcp-approval-long*` hold one live in-process approval whose countdown is frozen at
  90 s. Nothing is decided or executed.
- Twelve after shots have no before shot (see `reason` in the manifest). Five are the T6
  fixtures `ai-long-reply`, `ai-scrolled-up`, `ai-failure`, `mcp-approval-long` and
  `notes-long-edit`, whose states rely on behaviour added after `a45dd5c`. The seven
  narrow Chinese shots have none because T0 stored no 720×480, 115% or Chinese captures.

## Findings from these shots

- Fixed in T6: the AI dialog's transcript kept a fixed 360 px cap (414 px at 115%) and
  pushed the composer and Send out of a 720×480 window. The cap now follows the window.
  Covered by `the_ai_dialog_and_side_panel_fit_the_narrow_chinese_large_text_window`.
- Fixed in T6: the MCP status word ("Stopped") was drawn one letter per line, because its
  shrinkable label in a wrapping row was laid out at zero width. Covered by
  `mcp_settings_lead_with_state_and_client_config_and_fold_the_advanced_section` and
  `the_held_open_advanced_section_says_why_and_fits_the_narrow_large_text_window`.
- Fixed in T6: the folded settings item picker wrapped "本地 MCP Server" onto a second
  line that the header did not grow for, so the page covered the chosen item at 720×480
  and 115%. The item row is now one line that scrolls sideways and brings the chosen item
  into view (`final-zh/mcp-configuration-narrow-*`).
- Fixed in T6: at 720×480 and 115% the note editor's field block shrank and cut the scope
  row. The fields keep their height there, and in a shorter editor they scroll under a
  visible bar with the focused row or open scope picker brought into view. The tags label
  is now one word, with the comma rule in its placeholder (`final-zh/notes-long-edit-*`,
  `final-zh/notes-side-*`).
- Fixed in T6: a dangling note's reader title was laid out at zero width and drawn one
  letter per line over the dangling notice. The `a45dd5c` baseline already shows this
  defect (`baseline-en/notes-dangling-1120x720-dark.png`). The title now has its own line
  (`final-en/notes-dangling-1120x720-dark.png`).
- Fixed in T6 (A3): in the notes dialog the search field shrank to its icon, with New note
  beside it, and the filter row to its content width. The `a45dd5c` baseline and the
  earlier T6 dangling shot show it. The cause was not the dangling state but any open note
  with a line wider than the reader. The dialog measured the notes page as a block while
  its width was unknown, so taffy 0.9 laid the page out with `w_full` resolving against
  nothing. When that page came out exactly as wide as the dialog, the later layout at the
  real width matched the cached result and reused it. The page's wrapper is now a flex
  column, which only measures its children. Only `notes-dangling` was captured again
  (`final-en/notes-dangling-1120x720-dark.png`, CRC32 `d2203b70`). As a check, the
  unchanged `notes-empty`, `notes-dirty` and `notes-long-edit` shots were captured from the
  fixed tree into a scratch directory and matched their stored pixels. `notes-master-detail`
  differed only in its relative dates. The scratch copies were deleted. The re-captured shot
  says "19 days ago" where the other shots say "18 days ago", because the fixture's
  timestamps are fixed and the clock moved on.
- Foreground: the `final-zh` run recorded that another application took the foreground
  while it ran. The hidden capture window was never shown, and its manifest says so.

## Known limitations

These are recorded and left unchanged:

- F6 and Shift+F6 move between the terminal and a visible MCP approval banner. The keys
  are hard-wired, not a keymap binding, so they cannot be rebound. While a banner is
  visible they do not reach the terminal program. The step only moves focus to Reject and
  never approves.
- A session the application shows by itself does not ask about an edited note or
  provider draft: a connection the user was waiting for that finishes and is shown, or
  the fallback session shown after the current tab closes. The note draft stays in the
  global side panel and is not lost. Following a desktop notification asks first, like a
  tab switch.
- Closing the application window on Windows and Linux asks only about running transfers
  and forwards. An edited note or provider draft is dropped without a question, as it
  was before this change.
- The folded settings item row scrolls sideways, but nothing shows that more items are
  off screen.
- The rule that tags are comma-separated is only in the tags placeholder, so it is not
  shown once a note has tags.
