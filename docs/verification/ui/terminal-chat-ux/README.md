# Terminal and chat UX: before and after screenshots

Static hidden-window captures of the terminal pane, tab strip, split panes and AI chat
surfaces changed by the terminal-chat-ux workflow (requirements R1–R12). Every shot comes
from an in-process display fixture. No PTY, shell, SSH connection, model, provider or
network request is involved. A shot shows layout and visual state. It does not show that a
feature works. Behaviour is covered by the GPUI and unit tests named in the task results.
Only the Windows DirectX back-buffer readback path was used (`Window::capture_frame` of a
window created with `show:false, focus:false`), with this machine's fonts. Pixel
comparisons with other machines are not meaningful.

`before-after-manifest.json` pairs every after shot with its baseline. It records the
CRC32 of both: the pixel CRC32 from the capture manifests and the CRC32 of the PNG file
bytes. Where a shot has no baseline, the manifest gives the reason.

## Directories

| Directory | Side | Source | What it holds |
| --- | --- | --- | --- |
| `baseline/en/` | before | T1, captured before any code change | 14 scenarios, dark, English, 1120×720, 100% text |
| `baseline/zh/` | before | T1, captured before any code change | 3 narrow scenarios, light, Chinese, 720×480, 115% text |
| `final-en/` | after | commit `91f70cc` (after F1) | the 14 baseline scenarios plus `ai-empty-terminal` and `ai-history-grouped`, dark, English, 1120×720, 100% |
| `final-zh/` | after | commit `91f70cc` (after F1) | the same 16 scenarios, light, Chinese, 1120×720, 100%, plus the 3 narrow scenarios at 720×480 and 115% |

There are 35 after shots and 17 before shots. Both capture runs reported `status: ok`,
with planned = captured (16 and 19) and `failures: []`. The capture window was never
shown, and the foreground window did not change during either run.

Pairing, as recorded in the manifest:

- **17 same-variant pairs.** The 14 `final-en` shots pair with `baseline/en`, and the 3
  narrow `final-zh` shots pair with `baseline/zh`.
- **14 cross-variant references.** The 1120×720 light Chinese shots in `final-zh` pair with
  the dark English baseline of the same scenario, because the baseline took those
  scenarios only in dark English. These pairs are for comparing layout. The pixels cannot
  be compared.
- **4 shots with no baseline.** `ai-empty-terminal` and `ai-history-grouped`, in each
  language, are new scenarios added by A2, so they did not exist when the baseline was
  captured.

## Commands

Build once, then run the binary (the target directory on this machine is
`C:/Users/12976/.cargo/target`):

```text
cargo build --features ui-capture -j 4
shellune.exe --ui-capture --theme dark --language en --size 1120x720 --only terminal-local,terminal-tabs,terminal-split,terminal-broadcast,terminal-blocks,terminal-block-details,terminal-disconnected,terminal-tools-menu,terminal-scrolled-new-output,ai-empty,ai-history,ai-long-reply,ai-failure,ai-side,ai-empty-terminal,ai-history-grouped --out docs/verification/ui/terminal-chat-ux/final-en
shellune.exe --ui-capture --theme light --language zh --only terminal-local,terminal-tabs,terminal-split,terminal-broadcast,terminal-blocks,terminal-block-details,terminal-disconnected,terminal-tools-menu,terminal-scrolled-new-output,ai-empty,ai-history,ai-long-reply,ai-failure,ai-side,ai-empty-terminal,ai-history-grouped,terminal-overlay-busy-minimum,ai-long-reply-narrow,ai-side-narrow --out docs/verification/ui/terminal-chat-ux/final-zh
```

The Chinese run takes no `--size` filter. `--size 720x480` keeps only the scenarios that
define that size. The narrow shots come from their own scenario IDs
(`terminal-overlay-busy-minimum`, `ai-long-reply-narrow`, `ai-side-narrow`), which set
720×480 and 115% themselves.

## Evidence boundary

- **Display-only sessions.** The sessions are display fixtures fed fixed bytes. The tab
  bell, the command blocks (OSC 133), the lost connection and the AI failure (a fixture
  HTTP 503) are fixture state. Nothing ran and nothing was sent.
- **Relative times.** The AI conversation times are stamped relative to the capture's own
  clock. `ai-history-grouped` places conversations at yesterday, 3, 5 and 40 days before
  the run, so its groups are stable from one run to the next.
- **Static states only.** Hover, keyboard focus and open menus appear only where a fixture
  sets them. No shot holds the pointer over a message, gives a tab keyboard focus or opens
  a "More" menu.
- **Platform.** Only Windows was captured. macOS and Linux rendering is unverified.

## Per-requirement check

Each shot was opened and compared with its baseline. "Pass" means the observable result
the requirement names is visible in the shot. "Not visible" means the shot cannot show
it, and the reason follows.

| R | Shots | Result |
| --- | --- | --- |
| R1 return-to-bottom pill whole | `final-en/terminal-scrolled-new-output`, `final-zh/terminal-scrolled-new-output`, `final-zh/terminal-overlay-busy-minimum` | **Pass.** In the baseline the pill was cut at the right edge ("Jump to bottom (8) (" in EN and "Ctrl+S" in the 720×480 ZH shot). After: the whole pill sits inside the grid, showing the new-output dot, the arrow, the text, the line count (8 / 44 行) and the full `Ctrl+Shift+End` key. |
| R2 tab marks and pane count | `terminal-tabs`, `terminal-split`, `terminal-broadcast` (both languages) | **Pass.** The background bell on `zsh` is a small accent dot, not a word. Split tabs read `zsh ◫2` / `zsh ◫3`, a pane-count badge with the split icon in place of the old `zsh +1`. |
| R3 no Active chip, distinct icons | `terminal-split`, `terminal-broadcast` | **Pass.** The pane head has no `Active` chip, and the active pane is marked only by its accent frame. The pane's pop-out button uses the new pop-out glyph (an arrow leaving a box), and the title-bar focus button uses the new focus glyph (a framed dot). Both previously used the same square Maximize glyph. Broadcast chips and "Broadcast to 3 panes" are unchanged. |
| R4 ended pane dims its output | `terminal-disconnected` (both languages) | **Not visible: a fixture gap, not confirmed in pixels.** The banner reads "Disconnected · the connection was lost", but the grid region (x 30–900, y 130–610) is pixel-identical to the baseline: same colour histogram, same text colour (221,224,229). The fixture `show_disconnected` ends the session only in the workspace (`capture_end_session` → `workspace.session_failed`). The pane's own `PaneState` stays `Live`, and the dim path reads `!self.state.accepts_input()`. In the app, a real end reaches `PaneState::Lost/Exited` through source events, and the GPUI test `an_ended_session_dims_its_last_screen_and_its_output_still_copies` covers that path. This screenshot does not prove R4. |
| R5 block details and panel height | `terminal-block-details`, `terminal-blocks`, `terminal-overlay-busy-minimum` | **Pass.** Details show two visible actions (Run again; Send command block to AI) plus `…`, where the baseline showed six. Panel height stays within half the grid frame: about 267 of 962 px at 1120×720, and about 240 of 607 px at 720×480. The wide panel keeps its filter chips, and `<1 ms` and `—` show as expected. The folded filter drop-down needs a width that none of these shots has. |
| R6 menu alignment and info row | `terminal-tools-menu` (both languages) | **Pass.** "Terminal size" is a muted info row with no icon or hover fill, separated by a 1 px divider (y≈116 px). Every clickable item's text starts at the same left edge. "Reset font size" now has the refresh icon, where the baseline's text was outdented. |
| R7 bubble, time, fade | `ai-history`, `ai-failure`, `ai-long-reply`, `ai-side`, `*-narrow` | **Pass.** User bubbles use the neutral surface instead of the blue-tinted one. Edit and copy are hidden at rest. A repeated relative time is dropped: the Assistant header after "You · 29 days ago" carries no time, and the second question shows none. The transcript top fades when scrolled, as in `ai-long-reply-narrow`, `ai-side-narrow` and `ai-failure`. See Notes for the last-reply actions. |
| R8 code block toolbar | `ai-history`, `ai-failure`, `ai-long-reply` (both languages) | **Pass, with a P3 layout defect (see Findings).** The AI reply blocks show `Copy`, `Insert` and `Run` (复制 / 插入终端 / 运行) with icons and words, plus a `…` More button. Insert and Run are greyed, because the full-screen chat has no terminal. |
| R9 failure notice | `ai-failure` (both languages) | **Pass.** The notice moved from the composer bar into the transcript, below the failed question. It shows an icon and the category text ("The service is unavailable right now (HTTP 503)." / 服务暂时不可用（HTTP 503）。), with Retry (primary), Change model, Provider settings and a folded Details below. The raw fixture text is no longer the headline. |
| R10 model name whole | `ai-side`, `ai-empty-terminal`, `ai-side-narrow` | **Pass.** In the 1120×720 docked panel, `gpt-fixture` is whole and the provider shrinks: to nothing in EN, `…` in ZH and `Fixt…` beside the empty page. The baseline showed `Fix… g…`. |
| R11 context suggestions | `ai-empty-terminal` (new), `ai-empty` | **Pass, with a P3 scroll defect (see Findings).** With a terminal holding a failed block, the empty page shows "Diagnose last failed command (exit 1)" with the command, and "Ask about the recent terminal output" naming `pwsh`, above the generic examples. Without a terminal (`ai-empty`), only the three generic examples show. |
| R12 grouped list | `ai-history-grouped` (new), `ai-history`, `ai-empty` | **Pass.** The list is split under Today / Yesterday / Previous 7 days / Earlier (今天 / 昨天 / 过去 7 天 / 更早), and empty groups are absent: `ai-history` shows only Earlier. The empty list (`ai-empty`) shows a New conversation button. The scope-filter tooltips are hover-only, so no shot can show them. |

## Findings

These are defects seen in the after shots. They are recorded here and sent back to the
owning task. C1 does not change code.

1. **R8 / A1, P3: the labelled code toolbar floats in the middle of the row.** Copy,
   Insert, Run and More start right after a language label about 96 px wide (at x≈715 of
   a 1050 px-wide block in `final-en/ai-history`) and leave the right half of the header
   empty. The note-style icon toolbar is right-aligned, as in the baseline. The cause is
   in `src/app/markdown.rs`: `code_header_frame` gives the language label `flex_1()`, and
   in the worded row `labeled_code_row` also caps it with `max_w(CODE_LABELED_LANG_MAX_WIDTH)`.
   The label stops growing at 96 px, and nothing takes up the remaining width. A spacer
   after the capped label, or the cap applied to an inner text element, would restore the
   right alignment. Visible in every AI shot with a code block, in both languages.
2. **R11 / A2, P3: the docked empty page opens scrolled away from its heading.** In
   `ai-empty-terminal` (1120×720 with the command-block panel), the new suggestion cards
   make the page taller than the panel, and it opens with the scrollbar thumb at the
   bottom. EN shows only the cut-off lower half of the "Nothing from the terminal is sent
   unless you attach it. Try one of these:" line, and its heading is out of view. ZH shows
   the heading with the icon half cut. The privacy sentence is the line most worth
   reading before attaching anything. The fixture sets no scroll offset, so the empty
   page's own scroll position is the cause.
3. **R4 evidence gap, not a product defect.** As in the table above, the
   `terminal-disconnected` fixture does not move the pane's own state, so no shot shows
   the dimmed ended output. Visual proof would need a fixture that also ends the pane's
   own `PaneState`, the way a source end event does.

## Notes asked for by the owner

- **R7, last reply's actions.** The last assistant reply's copy, regenerate and more row
  now appears only on hover or keyboard focus, like the other messages. The baseline
  showed it at rest (`baseline/en/ai-history`). After, the row's height stays reserved, so
  a blank band below the last reply remains (`final-en/ai-history`, y≈540–595). The
  actions are no longer discoverable at a glance.
- **A1 review P3.** Provider settings in the failure notice opens the conversation's
  *current* provider. That provider may differ from the one that produced the failure if
  the user switched models after it.
- **A2 review P3.** An empty scope filter (for example Hosts with no host conversations)
  shows the generic empty-list text, not a message specific to that scope. None of these
  shots captures that state.
- **T3 review P3.** The split state (pane count and pane names) appears only in the tab
  title badge and its tooltip. The command palette, the OS window title and the AI context
  labels do not include it.
- **Focus ring contrast over hover or tinted tabs.** No fixture gives a tab keyboard focus
  or holds the pointer over a tab, so the ring is not in any shot. Its contrast over the
  hover fill and over the current-tab fill was **not checked visually**. It needs a
  fixture or a manual check.
- **Capture artifact.** Some `final-zh` terminal shots (`terminal-tabs`,
  `terminal-block-details`, `terminal-split`) show a light hover-style fill on the footer
  search button. It is probably a pointer-hover state left over in the hidden window
  from an earlier scenario. That explanation is unverified, and the fill does not affect
  any of the R1–R12 checks.
