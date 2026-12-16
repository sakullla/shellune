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
| `final-en/` | after | commit `3727072` (after F1 and the A1/A2 follow-up fixes) | the 14 baseline scenarios plus `ai-empty-terminal` and `ai-history-grouped`, dark, English, 1120×720, 100% |
| `final-zh/` | after | commit `3727072` (after F1 and the A1/A2 follow-up fixes) | the same 16 scenarios, light, Chinese, 1120×720, 100%, plus the 3 narrow scenarios at 720×480 and 115% |

There are 35 after shots and 17 before shots. Every after shot and both after
`capture-ui-manifest.json` files come from one build of commit `3727072`, captured in two
runs that started at 2026-12-16T03:29:58Z (EN) and 03:30:29Z (ZH). Both runs reported
`status: ok`, with planned = captured (16 and 19) and `failures: []`. The capture window
was never shown, and the foreground window did not change during either run. The CRC32s
in `before-after-manifest.json` were recomputed from these files.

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
- **Theme × language.** The plan captured only dark English and light Chinese. Light
  English and dark Chinese have no shots, so the readability of those two combinations
  rests on the GPUI tests (`check_every_theme_and_text_size`), not on pixels.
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
| R4 ended pane dims its output | `terminal-disconnected` (both languages) | **Pass.** `capture_end_session` now ends the pane itself, so the grid under the "Disconnected · the connection was lost" / 已断开 banner is drawn in the dimmed ink. See "R4 grid dimming" below for the measurements. The text is visibly weaker than the live state in both themes and stays readable. |
| R5 block details and panel height | `terminal-block-details`, `terminal-blocks`, `terminal-overlay-busy-minimum` | **Pass.** Details show two visible actions (Run again; Send command block to AI) plus `…`, where the baseline showed six. Panel height stays within half the grid frame: about 267 of 962 px at 1120×720, and about 240 of 607 px at 720×480. The wide panel keeps its filter chips, and `<1 ms` and `—` show as expected. The folded filter drop-down needs a width that none of these shots has. |
| R6 menu alignment and info row | `terminal-tools-menu` (both languages) | **Pass.** "Terminal size" is a muted info row with no icon or hover fill, separated by a 1 px divider (y≈116 px). Every clickable item's text starts at the same left edge. "Reset font size" now has the refresh icon, where the baseline's text was outdented. |
| R7 bubble, time, fade | `ai-history`, `ai-failure`, `ai-long-reply`, `ai-side`, `*-narrow` | **Pass.** User bubbles use the neutral surface instead of the blue-tinted one. Edit and copy are hidden at rest. A repeated relative time is dropped: the Assistant header after "You · 29 days ago" carries no time, and the second question shows none. The transcript top fades when scrolled, as in `ai-long-reply-narrow`, `ai-side-narrow` and `ai-failure`. See Notes for the last-reply actions. |
| R8 code block toolbar | `ai-history`, `ai-failure`, `ai-long-reply` (both languages) | **Pass.** The AI reply blocks show `Copy`, `Insert` and `Run` (复制 / 插入终端 / 运行) with icons and words, plus a `…` More button. The group is right-aligned in the header: `…` ends at x 1576, 16 physical px inside the block's right border at x 1592, and the language label `sh` stays at the left, as on the note-style icon toolbar. In each of these shots, the only pixels that changed since the first capture pass are in this header row. Insert and Run are greyed, because the full-screen chat has no terminal. |
| R9 failure notice | `ai-failure` (both languages) | **Pass.** The notice moved from the composer bar into the transcript, below the failed question. It shows an icon and the category text ("The service is unavailable right now (HTTP 503)." / 服务暂时不可用（HTTP 503）。), with Retry (primary), Change model, Provider settings and a folded Details below. The raw fixture text is no longer the headline. |
| R10 model name whole | `ai-side`, `ai-empty-terminal`, `ai-side-narrow` | **Pass.** In the 1120×720 docked panel, `gpt-fixture` is whole and the provider shrinks: to nothing in EN `ai-side`, `…` in ZH `ai-side`, and `Fixt…` / `Fixture…` beside the empty page. The baseline showed `Fix… g…`. |
| R11 context suggestions | `ai-empty-terminal` (new), `ai-empty` | **Pass.** With a terminal holding a failed block, the docked empty page opens at its top. The icon, the heading ("Ask about your terminal" / 向 AI 询问终端相关问题) and the whole privacy line ("Nothing from the terminal is sent unless you attach it. Try one of these:" / 除非你主动附加，终端内容不会被发送。可以试试：) are in view. Below them are "Diagnose last failed command (exit 1)" with the command, and "Ask about the recent terminal output" naming `pwsh`, then the generic examples. The page is taller than the panel, so the last example is cut by the panel's bottom edge, and the scrollbar shows that more content is below. Without a terminal (`ai-empty`), only the three generic examples show. |
| R12 grouped list | `ai-history-grouped` (new), `ai-history`, `ai-empty` | **Pass.** The list is split under Today / Yesterday / Previous 7 days / Earlier (今天 / 昨天 / 过去 7 天 / 更早), and empty groups are absent: `ai-history` shows only Earlier. The empty list (`ai-empty`) shows a New conversation button. The scope-filter tooltips are hover-only, so no shot can show them. |

## R4 grid dimming

Measured on the terminal grid region (physical x 30–900, y 130–610) of
`terminal-disconnected`. The glyph mask is every pixel that differs from the canvas
colour by more than 60 (sum of RGB) in the undimmed shot. The mask covers about 44,000
pixels, and the same positions are compared in each shot. "Mean bright channel" is the
mean of max(R, G, B) over the mask. The dark undimmed reference is
`baseline/en/terminal-disconnected-1120x720-dark.png`. The baseline has no light shot of
this scenario, so the light undimmed reference is the first pass's
`final-zh/terminal-disconnected-1120x720-light-zh.png` (commit `3c9089e`). In that shot the
pane was still `Live`, and its grid matched the baseline's text colours. Lc is the APCA
lightness contrast, computed with the same formula as `apca()` in `src/app/terminal.rs`.

| Theme | Canvas | Mean bright channel, undimmed → final | Plain text colour, undimmed → final | Lc plain text | Lc prompt blue | Lc cyan/teal |
| --- | --- | --- | --- | --- | --- | --- |
| dark (EN) | (14,16,20) | 188.3 → 121.3 | (221,224,229) → (138,141,145) | −87.3 → −40.5 | −60.3 → −30.0 | −62.3 → −29.8 |
| light (ZH) | (253,253,254) | 127.4 → 174.3 | (39,43,52) → (125,127,133) | 99.7 → 66.2 | 76.3 → 50.0 | 73.3 → 48.1 |

- In the dark theme the text moves towards the dark canvas, so the bright channel drops
  by about 36%. In the light theme the text moves towards the white canvas, so the bright
  channel rises. Both changes are what `ink()` does for an ended pane: mix 40% towards the
  background, then hold a floor of Lc 30 (`DIM_CONTRAST_FLOOR`).
- Each undimmed colour maps to exactly one final colour at the same pixels. The whole
  grid is dimmed, including the prompt, the green `ok` and the red `failed`. The banner,
  the tab and the footer are drawn at full strength.
- **Readability, light theme.** Every main glyph colour stays at Lc 48 or above, which is
  above APCA's Lc 45 floor for body text. In `final-zh/terminal-disconnected` all lines,
  including the CJK line 部署完成, read clearly as grey on white.
- **Readability, dark theme.** The plain text keeps Lc 40.5. The coloured prompt and
  cyan text sit at the Lc 30 dim floor (−29.8 comes from 8-bit rounding). Every line can
  still be read in `final-en/terminal-disconnected`, but the coloured text is plainly
  subdued. This is the designed floor, not a defect.
- The banner scenes (`terminal-banner-failed`, `terminal-banner-details` and
  `terminal-banner-long`) go through the same `capture_end_session` path. They are not
  part of this workflow's scenario set, so they were not recaptured here.

## Changes since the first capture pass

The first pass at commit `91f70cc` was replaced in full. Compared with it, these shots
changed:

- `terminal-disconnected` (both languages): the grid is dimmed (R4).
- `ai-history`, `ai-failure` and `ai-long-reply` (both languages): only the code-block
  header row changed, because the toolbar is now right-aligned (R8).
- `ai-empty-terminal` (both languages): the empty page opens at its heading (R11).
- `final-en/terminal-block-details`: the passed block's duration reads `8 ms` instead of
  `7 ms`. The scenario sets no duration, so the label is most likely the time the
  terminal measured while it was fed the long first block. That reading is an inference,
  and the label can differ by a millisecond from run to run.
- `final-zh` terminal shots and `final-zh/ai-side`: the light hover-style fill on the
  footer search button and the darker composer border from the first pass are gone (see
  Capture artifact below).

All other shots are pixel-identical to the first pass, and the per-requirement results
above still hold for them.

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
- **Capture artifact.** In the first pass, some `final-zh` terminal shots showed a light
  hover-style fill on the footer search button, and `final-zh/ai-side` showed a darker
  composer border. Neither appears in this run, which supports the idea that they were
  pointer-hover state left over in the hidden window from an earlier scenario. That
  explanation is still unverified, and neither state affects any of the R1–R12 checks.
