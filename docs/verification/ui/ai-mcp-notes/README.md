# AI, MCP and Runbook notes: before and after screenshots

Static hidden-window captures of the AI assistant, the MCP server page and approval
banner, and the Runbook notes. Every shot is drawn from an in-process fixture: no model,
provider, MCP client, listener, PTY or network endpoint is involved. A shot shows layout
and visual state. It is not evidence of streaming, approval timing, performance or
compatibility with real clients. Only the Windows DirectX readback path was used, with this
machine's fonts.

`before-after-manifest.json` pairs every after shot with its before shot. It records the
CRC32 of both shots and, where no before shot exists, the reason.

## Directories

| Directory | Side | Source | What it holds |
| --- | --- | --- | --- |
| `baseline-en/`, `baseline-zh/` | before | T0 captures stored at commit `a45dd5c` | 11 scenarios at 1120×720 and 100% text, dark and light |
| `before-zoom-en/` | before | captured in T6 from a `git archive` of `a45dd5c` | the same 11 scenarios, dark, English, at 90% and 115% |
| `before-narrow-en/`, `before-narrow-zh/` | before | captured in T6 from a `git archive` of `a45dd5c` | `ai-history`, `mcp-configuration`, `mcp-approval` and `notes-master-detail` at 720×480 and 115% |
| `final-en/`, `final-zh/` | after | T6 tree | all 25 `ai-*`, `mcp-*` and `notes-*` scenarios at their own size, dark and light (the delivery `capture-en`/`capture-zh` commands) |
| `final-zoom-en/` | after | T6 tree | the 16 regular-size scenarios, dark, English, at 90% and 115% |

The `a45dd5c` archive was changed in only two ways, both in the capture tool. It got the
`--zoom` option, and it got four `*-narrow` registry entries, each of which reuses an
unchanged `a45dd5c` fixture. No product code was changed, so these before shots show the T0
interface.

Commands used for the after side:

```text
cargo run --features ui-capture -- --ui-capture --out docs/verification/ui/ai-mcp-notes/final-en --theme both --language en --only ai-*,mcp-*,notes-*
cargo run --features ui-capture -- --ui-capture --out docs/verification/ui/ai-mcp-notes/final-zh --theme both --language zh --only ai-*,mcp-*,notes-*
cargo run --features ui-capture -- --ui-capture --out docs/verification/ui/ai-mcp-notes/final-zoom-en --theme dark --language en --zoom 90 --zoom 115 --size 1120x720 --only ai-*,mcp-*,notes-*
```

## Coverage

- Regular window (1120×720): dark and light, English and Chinese at 100% (`final-en`, `final-zh`).
  Dark English at 90% and 115% (`final-zoom-en`).
- Combined case, Chinese at 115% in a 720×480 window (`final-zh/*-narrow-*`): the AI dialog
  (`ai-history-narrow`, `ai-long-reply-narrow`) and side panel (`ai-side-narrow`), MCP
  settings (`mcp-configuration-narrow`) and approval (`mcp-approval-narrow`,
  `mcp-approval-long-narrow`), and the notes dialog (`notes-master-detail-narrow`,
  `notes-long-edit-narrow`) and side panel (`notes-side-narrow`). The same shots in
  English are in `final-en`.
- States: AI empty, history, long reply, scrolled up with unseen text, failure with Retry,
  and the provider editor. MCP configuration, long approval (unfolded) and error. Notes
  empty library, master-detail, edit, long edit, dirty draft and dangling scope.

## Fixture notes

- `mcp-configuration` (after only): the fixture also opens the advanced port and token
  section. T4 folds that section by default, and the state did not exist at `a45dd5c`.
  Without it the after shot would hide the port and token controls. The fixture still asks
  for the stopped HTTP preview, which T4 hides while the server is stopped.
- `ai-scrolled-up` holds a frozen in-memory partial reply with no request or task behind
  it, read from the top of the transcript and marked unseen.
- `ai-failure` marks the last question failed in memory with a fixture HTTP 503 reason.
  Nothing was sent.
- `mcp-approval*` hold one live in-process approval whose countdown is frozen at 90 s.
  Nothing is decided or executed.
- Fifty after shots have no before shot (see `reason` in the manifest). They are the T6
  fixtures `ai-long-reply`, `ai-scrolled-up`, `ai-failure`, `mcp-approval-long`,
  `notes-long-edit` and their narrow or side-panel variants. Their states rely on
  behaviour added after `a45dd5c` (the T3 follow and unseen marks, the per-conversation
  Retry, the T5 editor), so no matching fixture exists at the baseline.

## Findings from these shots

- Fixed in T6: the AI dialog's transcript kept a fixed 360 px cap (414 px at 115%) and
  pushed the composer and Send out of a 720×480 window. The cap now follows the window.
  Covered by `the_ai_dialog_and_side_panel_fit_the_narrow_chinese_large_text_window`.
- Fixed in T6: the MCP status word ("Stopped") was drawn one letter per line, because its
  shrinkable label in a wrapping row was laid out at zero width. Covered by
  `mcp_settings_lead_with_state_and_client_config_and_fold_the_advanced_section` and
  `the_held_open_advanced_section_says_why_and_fits_the_narrow_large_text_window`.
- Limitation, not changed: in Chinese at 115% and 720×480, the folded settings item
  picker wraps "本地 MCP Server" onto a second line that the picker header does not grow
  for. The selected chip is partly covered by the page (`final-zh/mcp-configuration-narrow-*`).
  The settings navigation code dates from before this work. The GPUI test font fits the
  row on one line, so a test cannot reproduce the problem.
- Foreground: the `before-zoom-en` run recorded that another application took the
  foreground while it ran. The hidden capture window was never shown, and its manifest
  says so.
