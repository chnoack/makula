# Makula

A clean, native PDF previewer for Linux, written in Rust. Makula runs natively
on Wayland (developed on [niri](https://github.com/YaLTeR/niri)) and takes its
look from Apple's Preview: a quiet header bar, the page as a sheet of paper
with a soft shadow on a neutral canvas, and nothing else.

Built with GTK 4, libadwaita and Poppler.

## Phase 1: basic functionality

- One preview view showing one page of a multi-page PDF, fit to the window
- Page turns forwards and backwards (keyboard, scroll wheel, header buttons)
- Zoom with `+` / `-` (header buttons, Ctrl+scroll and pinch work too), with panning when zoomed in
- Rotation in 90° steps with `r` / `l` (current page) and `R` / `L` (all pages)
- `s` saves changes back into the PDF. The file is only written if something changed; the title shows “Edited” until then, and quitting or closing the window asks whether to save. Changes are appended as an incremental update (the original bytes stay untouched) via a temporary file that atomically replaces the original
- Text selection with the mouse (drag; double-click for a word, triple-click for a line)
- Copy to the system clipboard (mouse selections also go to the primary selection for middle-click paste)
- A ratatui-style footer listing the shortcuts. Every entry is clickable, so each keyboard command also works with the mouse
- Help (`?`) and About (`i`) modals
- No menu bar

## Keyboard

| Key                      | Action                                   |
|--------------------------|------------------------------------------|
| `Page Down`, `Ctrl+F`    | Next page (also `Space`)                 |
| `Page Up`, `Ctrl+B`      | Previous page (also `Shift+Space`)       |
| `↑ ↓ ← →`, `j` `k`       | Scroll a zoomed page; turn pages when it fits |
| `Home` / `End`, `g` / `G`| First / last page                        |
| `+` / `-`                | Zoom in / out (10 %–800 %; also `=`, `Ctrl++`, `Ctrl+-`) |
| `0`                      | Fit the page to the window               |
| `r` / `l`                | Rotate the current page 90° right / left |
| `R` / `L`                | Rotate all pages 90° right / left        |
| `v`                      | Select the text layer of the current page|
| `V`                      | Select the text layer of the whole document |
| `y`                      | Copy the selection (also `Ctrl+C`)       |
| `Esc`                    | Clear the selection                      |
| `o`                      | Open a document                          |
| `s`                      | Save changes (rotation) into the PDF — only if there are any |
| `?`                      | Navigation and shortcut help             |
| `i`                      | Application information                  |
| `q`                      | Quit (asks to save unsaved changes)      |

## Mouse

| Gesture             | Action                         |
|---------------------|--------------------------------|
| Drag on the page    | Select text                    |
| Double/triple-click | Select a word / a line         |
| Click               | Clear the selection            |
| Scroll wheel        | Turn pages, or pan when zoomed in |
| Ctrl+scroll, pinch  | Zoom around the pointer        |
| Header buttons      | Rotate page left/right, zoom out/in, previous/next page |
| Right-click         | Also: zoom and rotate the page or all pages |
| Right-click         | Copy / Select Page / Select All|
| Footer entries      | Run the listed command         |
| Drop a file         | Open it                        |

## Building

Requirements: Rust ≥ 1.92, GTK ≥ 4.18, libadwaita ≥ 1.6, poppler-glib.

```sh
# Arch / CachyOS
sudo pacman -S gtk4 libadwaita poppler-glib
# Debian / Ubuntu
sudo apt install libgtk-4-dev libadwaita-1-dev libpoppler-glib-dev
# Fedora
sudo dnf install gtk4-devel libadwaita-devel poppler-glib-devel

cargo run --release -- path/to/document.pdf
cargo test
```

To install locally:

```sh
cargo install --path .
install -Dm644 data/io.github.makula.Makula.desktop ~/.local/share/applications/io.github.makula.Makula.desktop
```

## Project layout

```
src/
├── main.rs       application entry point
├── viewer.rs     window, page canvas, rendering, mouse handling
├── commands.rs   the one table of commands, key bindings and help texts
├── selection.rs  selection model and text extraction (Poppler)
├── layout.rs     zoom, page fitting and coordinate conversion
├── rotation.rs   90° page rotation maths
├── save.rs       writing changes back into the PDF (lopdf, incremental update)
├── footer.rs     ratatui-style shortcut footer
├── dialogs.rs    help and about modals
└── style.rs      stylesheet
```

## License

MIT. See [LICENSE](LICENSE).

Makula links against Poppler, which is licensed under the GPL. Binary
distributions of Makula therefore have to meet Poppler's GPL terms.
