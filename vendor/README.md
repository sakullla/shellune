# Patched dependencies

## `gpui` 0.2.2

This copy is the released 0.2.2 crate with the patches listed below. The root
`Cargo.toml` routes `gpui` here with `[patch.crates-io]`. On a GPUI upgrade, go
through the list: re-apply each patch the new release does not already contain, and
re-run the check each one names before accepting the upgrade.

| patch | files | why |
| --- | --- | --- |
| Window movement | `src/window.rs` | reuse the drawn frame during same-display moves while still notifying bounds observers. Check by dragging, resizing, and moving between displays with different scale factors |
| Desktop image tiles | `src/window.rs`, `src/platform/windows/shaders.hlsl`, `src/platform/mac/shaders.metal` | adjoining desktop tiles share physical pixel edges and enlarged cursors sample only their own atlas image |
| Remote desktop frames and cursors | `src/assets.rs`, `src/platform/mac/{bitmap_cursor,metal_atlas,platform}.rs` | immutable shared BGRA tiles, retirement of replaced atlas keys, and hit-tested native AppKit bitmap cursors |
| Frame readback | `src/platform.rs`, `src/window.rs`, `src/platform/windows/{window,directx_renderer}.rs` | the capture tool reads the frame a hidden window rendered |
| Offscreen Metal rendering | `Cargo.toml`, `src/{app,platform,window}.rs`, `src/platform/mac/{platform,window,metal_renderer}.rs` | the opt-in `offscreen` feature lets the capture tool render a hidden macOS window without presenting or activating it |
| Scoped focus traversal | `src/{window,tab_stop,elements/div}.rs` | Tab and Shift-Tab stay inside the active dialog or popover and reveal controls as focus moves |
| Current-frame test bounds | `src/window.rs` | clearing a recycled test frame removes the bounds of controls that have disappeared |
| Open dialog test support | `src/{app/test_context,platform/test/platform}.rs` | GPUI tests can select one or more files or cancel an open dialog and check the original options |
| Dynamic test selectors | `src/app/test_context.rs` | `debug_bounds` borrows a selector for the lookup so list and message tests need no leaked strings |
| Initial window background | `src/platform.rs`, `src/platform/windows/window.rs` | a light window does not open on a black flash |
| Clipboard images and mixed items | `src/platform.rs`, `src/platform/windows/{clipboard,dib}.rs`, `src/platform/windows.rs`, `src/platform/linux/x11/{client,clipboard}.rs`, `src/platform/linux/wayland/clipboard.rs`, `src/platform/mac/platform.rs` | remote-desktop clipboard: screenshots and text-plus-image copies; macOS and Windows expose the pasteboard change count so an unchanged image need not be read again |
| Truncated text measure cache and line wrapping | `src/elements/text.rs`, `src/text_system/{line_layout,line_wrapper}.rs` | a truncated line draws its "…" at a glyph boundary |
| Scroll chaining | `src/elements/div.rs` | the innermost scroll container that can still move takes the wheel and stops it; one at its end passes it on, so a list inside a scrolling dialog no longer turns both |
| Initial scroll target | `src/elements/div.rs` | resolve child scroll requests using the current frame's bounds and overflow axes before clamping the offset. Check with `template_focus_follows_the_last_required_field_and_its_preview_line` |
| Unchanged window title | `src/platform/mac/window.rs` | `set_title` returns early when the title is the one the window already has, so a repeated title does not relayout the title bar and reset the mouse pointer |
| Cursor readback for tests | `src/window.rs` | `Window::cursor_style_for_test` (test-support only) reads the cursor the drawn frame asks for under the mouse, since test windows are never hovered and never set the platform cursor. Check: the terminal pointer tests in `src/app/tests.rs` |
| Window button visibility | `src/platform.rs`, `src/window.rs`, `src/platform/mac/window.rs` | `Window::set_window_buttons_hidden` hides or shows the macOS traffic lights so focus mode can give the session the top of the window; a no-op elsewhere. Check: enter and leave focus mode on macOS, the buttons disappear and return |
| Path textures on demand | `src/platform/mac/metal_renderer.rs` | a macOS window holds the two window-sized path textures only while it draws paths. Check: the extracted module tests under "Path textures on demand" |
| Layout measure functions | `src/taffy.rs` | the text a frame was laid out with is freed with the frame. Check: `cargo test -p shellune --bin shellune a_frame_keeps_no_text_it_measured` |

### Frame readback

The capture tool must read the frame the hidden window actually rendered. The
released crate has no public CPU readback, so this copy adds one small, rendering-
neutral API:

- `src/platform.rs`: public `FrameImage` and a default
  `PlatformWindow::capture_frame` that returns `None`.
- `src/window.rs`: public `Window::capture_frame`.
- `src/platform/windows/window.rs`: forwards to the DirectX renderer.
- `src/platform/windows/directx_renderer.rs`: copies the swap-chain back buffer to a
  staging texture and returns tightly packed RGB.

Other platforms keep the default `None` for this API. Check the hidden-window
capture probe after re-applying.

### Offscreen Metal rendering

Shellune's `ui-capture` feature enables GPUI's `offscreen` feature. On macOS,
`Application::offscreen` runs the event loop without requesting Dock activation.
`Window::draw_offscreen` advances frame callbacks and layout for a hidden window.
`Window::capture_offscreen` reuses the Metal renderer's normal drawing path with
a separate BGRA texture. It waits for the command buffer and reads back RGB,
synchronising managed memory on discrete GPUs. Visible windows reject this path.

On a Mac with Metal, run
`cargo run --features ui-capture -- --ui-capture --language zh --theme light --only home-hosts --out target/capture-check`
and inspect the PNG and manifest. A normal launch must still present to a drawable.

### Scoped focus traversal and current-frame bounds

`Window::cycle_focus_within` walks the rendered tab order in either direction,
wraps within the supplied focus scope and returns the chosen control's bounds.
Divs record bounds at insertion and the tab stop map preserves them when
replaying cached elements. The caller can scroll the focused control into view.
Separately, `Frame::clear` clears the selector bounds in test builds so a closed
popover cannot reappear in a query two frames later.

Check dialog traversal, scrolling and dismissal with
`cargo test -p shellune --bin shellune --all-features -- host_dialog_ux ai_ux`.

### Initial window background

A new window is filled with its class background brush before its first frame is
drawn, and the released crate always uses black, so a light theme opened on a black
flash.

- `src/platform.rs`: public `set_initial_window_background(Rgba)`, stored in an
  atomic, and the crate-internal `initial_window_background()` that reads it.
- `src/platform/windows/window.rs`: the window class's brush is that colour; a window
  opened after the application asked for another colour (a theme switch) replaces
  the class brush before it is shown and frees the old one.

Other platforms keep their own behaviour. Check after re-applying: open the
application with the light theme and watch for a black frame.

### Truncated text measure cache

A text element measures itself once per width the layout asks about and paints the
lines of the last measure it kept. In the released crate a one-line text
(`white-space: nowrap`) reused its first measure whenever it was asked again, because
the cache compared only the wrap width, which is `None` for every one-line measure.
The first ask is usually for the text's natural width, with no definite width and so
no truncation; the later ask at the width the row gives it returned that first,
uncut layout, `truncate_line` never ran, and the line was clipped at the element's
edge without its "…" ("roo", "1 connec" on the home page, a host address cut in
the middle of a number).

- `src/elements/text.rs`: `TextLayoutInner` keeps the `truncate_width` its lines were
  shaped at, and the measure cache is used only when that width is the same as the
  one being asked about, as well as the wrap width.
- `src/elements/text.rs`: each measure truncates a copy of the element's runs. The
  released closure truncated the runs it captured in place, so once a line could be
  measured at a second width, the whole text was cut with the runs of the first cut:
  on Windows a run then ended inside a character and DirectWrite's layout panicked
  ("end byte index 3 is not a char boundary; it is inside '台'" on the Chinese home
  page). The test platform's text system ignores runs, so also run
  `shellune --ui-capture --language zh --only home-hosts,ai-history-grouped`.
- For a paragraph with both `line_clamp` and `text_ellipsis`, word wrapping can
  leave considerable space unused on the first line. The last visible line then
  ended mid-glyph. `truncate_wrapped_line` uses the painter's wrap boundaries
  and reserves room for the suffix at the end of that line. This applies to
  history titles and toast previews. Unclamped text keeps the original path.

After re-applying, run
`cargo test -p shellune --bin shellune -- cut_words_in_rows_banners_and_sidebars_end_in_a_drawn_ellipsis history_keyboard_navigation`.
Both tests read the shaped text back.

### Clipboard images and mixed items

The remote-desktop clipboard carries images and text together. The released crate
could neither read a bitmap-only Windows clipboard nor write an image on X11, wrote
only the first entry of an item on Windows, and on every platform read one entry: a
copy that offers both text and an image (spreadsheet cells, a slide, a picture with
its caption) lost one of them.

- `src/platform.rs`: public `ClipboardItem::new_entries(Vec<ClipboardEntry>)`, so an
  application can build one item holding a text and an image.
- Reading, on every platform: an item holds the first text and the first image the
  clipboard offers, instead of only the first of either. Callers that want text
  (`ClipboardItem::text`) get the text of a mixed copy; callers that look for an
  image find it beside the text. An item holding one entry reads as before.
- `src/platform/windows/clipboard.rs`, read: the formats are enumerated as before;
  the first text format (`CF_UNICODETEXT`, or `CF_HDROP` file names) and the first
  encoded image format each give an entry, in the order the program offered them.
  When no encoded image is offered, `CF_DIB` (else `CF_DIBV5`) is decoded to a PNG
  `ClipboardEntry::Image`, also beside text. PrintScreen, the snipping overlay and many
  older programs offer only a bitmap; Excel and PowerPoint offer one beside their
  text. An encoded image offered beside the bitmap still wins.
- `src/platform/windows/clipboard.rs`, bitmap cache: converting a bitmap to PNG takes
  about 100 ms for a 4K screen in a release build, and callers read the clipboard
  while drawing (the terminal and text-field context menus check for something to
  paste on every frame they are open). The converted entry is kept with the clipboard
  sequence number (`GetClipboardSequenceNumber`) it was read at, and served again
  until the number changes; a bitmap that would not convert is remembered the same
  way. Nothing is cached when the number is 0 (a session that may not see it).
- `src/platform/windows/clipboard.rs`, write: the first text entry and the first
  image entry are both written, instead of only the first entry; one failing does not
  keep the other off. An image is written as before (its own format plus PNG) and
  also as `CF_DIB`, because Paint, Office and similar programs paste only a bitmap.
  Images whose bitmap would exceed 256 MiB get no `CF_DIB` copy.
- `src/platform/windows/dib.rs` (new, declared in `src/platform/windows.rs`): the
  DIB-to-PNG and image-to-DIB conversions. Decoding uses `image`'s `BmpDecoder` without
  a file header, refuses a header that claims more than 512 MiB of pixels, and makes
  a 32-bit bitmap opaque when its alpha is zero everywhere; writing produces a
  `BITMAPINFOHEADER` with 32-bit `BI_RGB` rows bottom-up.
- `src/platform/linux/x11/client.rs` and `clipboard.rs`: writing an item that holds an
  image calls `Clipboard::set_image` (unused before), which now offers the image under
  the atom of its own format - it used to label every image `image/png` - and the
  item's text as `UTF8_STRING` beside it. Items without an image are written as
  text, as before.
- `src/platform/linux/x11/clipboard.rs`, read: `Inner::read` became `Inner::read_each`,
  which asks the owner for its `TARGETS` once and then reads the first offered format
  of each group; `get_any` passes the text formats and the image formats as two groups.
  It used to pass one list with the images first, so a copy offering both gave only
  the image. A group that fails does not keep the other out; `get_any` fails only when
  neither gives anything.
- `src/platform/linux/wayland/clipboard.rs`, read: the offer's text and its image are
  both read (`DataOffer::read_text_and_image`); it used to read the image only when
  there was no text.
- `src/platform/mac/platform.rs`: reading takes the string and then the first
  supported image type; it used to stop at the string. Writing an item with several
  entries also puts its first image on the pasteboard, in its own type, beside the
  text; it used to drop it.

Not changed: Wayland still writes text only, so an image cannot be put on the
clipboard there. X11 serves the selection in one property change, without INCR, so
an image larger than the X server's maximum request length (about 16 MiB with
BIG-REQUESTS on Xorg) cannot be handed to a requesting program. The macOS changes
have not been compiled on macOS (see below).

Check after re-applying: the conversion tests in `dib.rs`. `gpui` is not a member of
this workspace, so `cargo test -p gpui` is refused; the file depends only on `image`
and `anyhow` and is tested through a throwaway crate outside the workspace:

    # target/gpui-dib-tests/Cargo.toml
    [package]
    name = "gpui-dib-tests"
    version = "0.0.0"
    edition = "2024"
    publish = false

    [workspace]

    [dependencies]
    anyhow = "1"
    image = "0.25"

    # target/gpui-dib-tests/src/lib.rs
    #[path = "../../../vendor/gpui/src/platform/windows/dib.rs"]
    #[allow(dead_code)]
    mod dib;

    cargo test --manifest-path target/gpui-dib-tests/Cargo.toml

The Windows read and write paths themselves need a real clipboard: copy a
PrintScreen image and paste it in a desktop pane; copy an image in the application
and paste it in Paint; copy cells in Excel and check that a desktop pane offers the
remote side both the text and the picture.

The platform reads were checked with throwaway programs that include the vendored
file through `#[path]` and stand in the few `crate::` types it names
(`ClipboardItem`, `ClipboardEntry`, `ClipboardString`, `Image`, `ImageFormat`, `hash`):

- Windows (`clipboard.rs` and `dib.rs`): put `CF_UNICODETEXT` + `CF_DIB`, `CF_DIB`
  alone, text alone, `PNG` + text, and text + `PNG` + `CF_DIB` on the real clipboard,
  write a text-plus-PNG item with `write_to_clipboard`, and read each back with
  `read_from_clipboard`; time a 4K bitmap beside text on the first and later reads.
  Another program (clipboard history) may hold the clipboard for a moment after each
  change, so the probe retries opening it.
- X11 (`clipboard.rs`, plus a stand-in `util` crate with `defer`), under `xvfb-run`:
  a child process owns `CLIPBOARD` with an image and a text, an image alone, or a text
  alone; the parent reads it with `get_any`.

The Linux build (X11 and Wayland) is checked with `cargo check -p gpui` on Linux. The
macOS build cannot be checked from Windows or Linux: `gpui_media` generates its
bindings from the macOS SDK.

### Path textures on demand

Paths are rasterized into a window-sized 4x MSAA texture, resolved into a second
window-sized texture and copied from there to the drawable. The released macOS renderer
creates both on every resize and keeps them for the life of the window: 20 bytes per
device pixel (about 100 MB of texture for a 2560x1920-pixel window), although Shellune
draws paths only in the monitor's charts.

- `src/platform/mac/metal_renderer.rs`, `update_drawable_size`: a resize creates no
  path texture; it only drops textures of another size.
- `prepare_path_textures`, called by `draw` before anything is encoded: a frame with
  paths creates the textures at the drawable's size unless they exist already (never
  at size 0, which aborts the process); after 60 consecutive drawn frames without a
  path both are released. A window that draws nothing releases nothing until it draws
  again.
- Releasing does not wait for the GPU. The renderer's command buffers come from
  `-[MTLCommandQueue commandBuffer]`, which retains the resources encoded into it until
  it completes. A renderer changed to `commandBufferWithUnretainedReferences` would have
  to keep the textures alive itself.
- `create_path_intermediate_textures`: on Apple GPUs (`supportsFamily: Apple7`, every
  Mac with Apple silicon) the MSAA texture is `Memoryless` and only a render target, so
  its samples stay in tile memory instead of taking 16 bytes per device pixel. This
  holds only while `draw_paths_to_intermediate` starts with `Clear`, ends with
  `MultisampleResolve` and is the texture's only user: a pass that loads or stores the
  samples needs `Private` again. Other GPUs keep `Private`.
- Missing textures (size 0, or Metal returned nil, which the `metal` crate's
  `new_texture` does not check) leave the paths out of that frame and are logged once
  per run of failures. The released code reported them as "scene too large", which
  doubled the instance buffer up to 256 MiB and dropped the whole frame. A buffer that
  is really too small still grows as before.

Not changed: the resolve texture, texture formats, sample count, shaders, draw order and the pixels drawn;
the Windows and Linux renderers still create their path textures on resize.

Check after re-applying: when the textures are created and released is decided by the
`path_textures` module inside `metal_renderer.rs`, which uses no Metal type. `gpui` is
not a workspace member, so its tests are run by cutting the module out of the file, from
the repository root:

    mkdir -p target/gpui-path-textures
    sed -n '/^mod path_textures {$/,/^}$/p' \
        vendor/gpui/src/platform/mac/metal_renderer.rs \
        > target/gpui-path-textures/lib.rs
    rustc --edition 2024 --test -A dead_code \
        -o target/gpui-path-textures/tests target/gpui-path-textures/lib.rs
    target/gpui-path-textures/tests

Six tests must run; none means the extraction no longer finds the module. Then build
on macOS with `cargo build -p shellune`, open the monitor and check that its charts are
drawn, also after resizing the window and after closing and reopening the panel. Run it
once with `MTL_DEBUG_LAYER=1`: Metal's validation stops the process if a memoryless
texture is loaded, stored or read. A memoryless pass also fails if its geometry overflows
the GPU's tile buffer; 8.5 million vertices in one pass still drew the same picture on
Apple silicon, and the monitor uses about a thousand.

### Layout measure functions

Every text of a frame gives the layout tree a function that measures it and owns its
shaped lines. The window clears the tree after each frame, but `TaffyTree::clear` of taffy
0.9.0 forgets the nodes and not the context stored for them. The released GPUI therefore kept the
functions until a later frame had a measured node with the same number: after a long AI
conversation was closed, its shaped code blocks stayed in memory for as long as shorter
pages were drawn.

- `src/taffy.rs`: `TaffyLayoutEngine` lists the nodes it gave a measure function, and
  `clear` drops those functions before it clears the tree. The slots themselves are kept
  for the next frame, as before.

Not changed: how anything is measured or laid out, and when the tree is cleared. The same
functions were dropped before, one frame or many frames later. Drop the patch once taffy
clears its contexts itself. Check after re-applying:
`cargo test -p shellune --bin shellune a_frame_keeps_no_text_it_measured`, which fails
without it.

## `alacritty_terminal` 0.26.0

This copy is the released 0.26.0 crate without its `tests` directory (46 MB of
recordings), its `Cargo.lock` and the `[[test]]` entry that names the recordings. The root
`Cargo.toml` routes the crate here with `[patch.crates-io]`.

A row holds 24 bytes for every column, also for the blank ones after its text: 10,000
lines of history in a 140-column window took 36 MB, whatever was in them. The patch keeps
a history line only up to its last different cell.

- `src/grid/row.rs`: a compact row holds its cells up to and including the first of the equal ones at
  its end, and counts the `missing` rest. Reading a missing cell gives that last one, so a
  line that ends in a background colour or in linked blanks is compact too. Everything
  that changes a row fills it up first. `compact_into` makes the line that leaves the
  screen compact and hands its memory to the line that comes in, so a full history
  allocates next to nothing per line.
- `src/grid/row.rs`: rows can no longer be read as slices, because a compact row has none
  to give. Code that did so does not compile; it indexes a column or iterates. Slices to
  write to are `cells_mut` and `range_mut`, which `src/term/mod.rs` uses.
- `src/grid/storage.rs`, `src/grid/mod.rs`: `scroll_up` calls `compact_into` for lines
  that go into history; rows made in advance for the history start compact.
- `src/grid/resize.rs`: after a resize the lines on the screen are complete and those in
  history compact. The reflow is the released one.
- `src/term/cell.rs`: finding the equal cells at the end of a line, and `line_length`,
  without a branch per field and cell.
- `src/grid/mod.rs`: `Grid::lines_scrolled_out` counts the lines that left a full history.
  `TerminalCore` told this from the addresses of the rows' cells, which now move.
- `src/grid/row.rs`: `with_full_rows` (debug builds only) and `allocated_cells`, for tests.

Not changed by this: what any cell reads as, the number of history lines, reflow,
selection, search, and the alternate screen, which has no history. Lines on the screen are
always complete.

Two behaviours differ from the released crate on purpose, because each made the application
panic and lose its sessions. Drop them once a release contains them:

- `src/grid/mod.rs`, `scroll_up`: the display offset grows only when the scrolled region
  starts at the first line. Only then do lines go into history. The release also adds to it
  when a program scrolls or deletes lines below fixed ones (DECSTBM, `CSI M`, `CSI S`): the
  text someone had scrolled back to moved away, and the offset could pass the oldest line,
  where drawing reads a line that does not exist.
- `src/selection.rs`, `range_block`: a block that covers no whole column has no range. In the
  release a block dragged from the right half of a column to the left half of the same one,
  some rows below, started after it ended; in the last column it started past the line, and
  reading its text panicked. A block that covers a column is as before.

Check after re-applying, both of them:

- `cargo test -p shellune-terminal`. `tests/compact_scrollback.rs` compares every cell,
  the cursor, selections and searches with complete rows, through random output and
  resizes. `scrolling_part_of_the_screen_leaves_a_view_of_the_history_alone` and
  `a_block_within_one_column_selects_nothing_or_that_column` check the two differences.
- The released crate's own tests, including the recordings, from the repository root:

      version=$(ls -d ~/.cargo/registry/src/*/alacritty_terminal-0.26.0 | head -1)
      rm -rf target/alacritty-check && cp -R "$version" target/alacritty-check
      rm -rf target/alacritty-check/src target/alacritty-check/Cargo.lock
      cp -R vendor/alacritty_terminal/src target/alacritty-check/src
      printf '\n[workspace]\n' >> target/alacritty-check/Cargo.toml
      cargo test --manifest-path target/alacritty-check/Cargo.toml

  134 unit tests and 45 recordings must pass. Two of the unit tests are ours:
  `scroll_up_below_fixed_lines_keeps_display_offset` and `block_without_a_whole_column`.

`cargo run --release -p shellune-terminal --example scrollback_memory` prints what the
history takes, and `--example flood` how fast output is parsed.

## `xattr` 0.2.3

`gpui` 0.2.2 → `gpui_http_client` → `zed-async-tar` (default feature `xattr`) →
`xattr` 0.2.x. `xattr` 0.2.3 names `libc::ENOATTR` on Linux, but current `libc` 0.2
releases no longer export that constant for Linux, so the Linux build fails with
`E0425: cannot find value ENOATTR in crate libc`.

This copy is the released 0.2.3 crate with one change in `src/sys/mod.rs`: on Linux
and Android `ENOATTR` is `libc::ENODATA` (glibc and bionic define `ENOATTR` as
`ENODATA`); every other platform keeps `libc::ENOATTR`. The root `Cargo.toml` routes
the dependency here with `[patch.crates-io]`.

Remove this directory and the patch entry once `gpui` no longer pulls in `xattr` 0.2.

## `ssh-key` 0.7.0-rc.11

`russh` 0.64.1 re-exports `ssh-key` `0.7.0-rc.11`, whose `AlgorithmName::new`
rejects every `Algorithm::Other` name without an `@domain` suffix. That blocks
parsing and encoding standard unnamespaced IETF composite post-quantum SSH key
names (`draft-ietf-sshm-composite-sigs`, OpenSSH 10.6+):

- `ssh-mldsa44-ed25519`
- `ssh-mldsa87-p384`

This copy is the released `0.7.0-rc.11` crate with two minimal patches, routed
from the root `Cargo.toml` via `[patch.crates-io]`:

- `src/algorithm/name.rs`: allow only `"ssh-mldsa44-ed25519"` and
  `"ssh-mldsa87-p384"` in `AlgorithmName::new` without `@domain` (and handle
  them without panicking in `certificate_type()`). Every other unnamespaced
  unknown algorithm name (such as `"ssh-future9"`) continues to be rejected,
  and experimental `@openssh.com` PQ suffixes / SLH-DSA are never accepted by
  Shellune.
- `src/private/opaque.rs`: implement `Drop` on `OpaquePrivateKeyBytes` to
  zeroize private key material on drop.

Remove this directory and the patch entry once upstream `ssh-key` (and `russh`)
natively support `ssh-mldsa44-ed25519` and `ssh-mldsa87-p384`. Check after
re-applying: `cargo test -p shellune-ssh --all-features` (including the
`ssh-future9` rejection test and composite PQC key round-trip tests).

## Protocol libraries

There is no `freerdp`, `winpr` or `libvncserver` here, and the build downloads
nothing: the RDP client (`crates/desktop/src/rdp`) and the VNC client
(`crates/desktop/src/vnc`) are part of that crate. That crate compiles no C and has
no build script. A release therefore needs no native prefix built
before `cargo build --workspace --release`, links no protocol library, and carries
no protocol library license text beside Shellune's `LICENSE`.

`ring`, the crypto backend of the SSH and TLS stacks, is the only dependency that
compiles C of its own; it does so inside its own build script, from sources it ships.

### Scroll chaining

The released crate applies a wheel event to every scroll container under the
pointer: a host list inside a scrolling dialog moved together with the dialog. The
patch keeps each container's maximum scroll from its last prepaint
(`Interactivity::scroll_max`) and, in `paint_scroll_listener`, clamps the new offset
first: when it changes, the event is consumed (`stop_propagation`); when the
container is already at its end, the event reaches the containers behind it. The
scroll listener is registered before the element's own mouse listeners, so its
`on_scroll_wheel` handlers (dispatched in reverse) still run when the container
consumes the wheel - the settings page drops its pending category reveal there. Check
after re-applying: a host picker in the port-forwarding dialog scrolls without moving
the dialog, and keeps scrolling the dialog once the picker reaches its end.

### Unchanged window title

On macOS the released `set_title` always calls `changeWindowsItem:title:filename:`,
`setTitle:` and `move_traffic_light()`. Each call relayouts the title bar, and
AppKit then resets the mouse pointer to an arrow until GPUI's next frame sets the
element's cursor again, so a window retitled many times a second makes the pointer
flicker. The patch compares the requested title with the window's current one
(`get_title`) and returns without touching AppKit when they are equal. Shellune
itself no longer gives the window a program's (animated) title; this guard covers
any other caller that repeats a title. Other platforms are unchanged. Check after
re-applying: on macOS, run
`while :; do for s in ⠋ ⠙ ⠹ ⠸; do printf '\e]0;%s omp\a' $s; sleep 0.08; done; done`
in a local shell and hold the pointer over the terminal: it stays an I-beam.
