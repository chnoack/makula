# Makula

A clean, native PDF previewer for Linux, written in Rust. Makula runs natively
on Wayland (developed on [niri](https://github.com/YaLTeR/niri)) and takes its
look from Apple's Preview: a quiet header bar, the page as a sheet of paper
with a soft shadow on a neutral canvas, and nothing else.

Built with GTK 4, libadwaita and Poppler.

## Phase 1: basic functionality

- One preview view showing one page of a multi-page PDF, fit to the window
- Page turns forwards and backwards (keyboard, scroll wheel, header buttons)
- Text selection with the mouse (drag; double-click for a word, triple-click for a line)
- Copy to the system clipboard (mouse selections also go to the primary selection for middle-click paste)
- A ratatui-style footer listing the shortcuts. Every entry is clickable, so each keyboard command also works with the mouse
- Help (`?`) and About (`i`) modals
- No menu bar

## Keyboard

| Key                      | Action                                   |
|--------------------------|------------------------------------------|
| `Page Down`, `Ctrl+F`    | Next page (also `→` `↓` `j` `Space`)     |
| `Page Up`, `Ctrl+B`      | Previous page (also `←` `↑` `k`)         |
| `Home` / `End`, `g` / `G`| First / last page                        |
| `v`                      | Select the text layer of the current page|
| `V`                      | Select the text layer of the whole document |
| `y`                      | Copy the selection (also `Ctrl+C`)       |
| `Esc`                    | Clear the selection                      |
| `o`                      | Open a document                          |
| `?`                      | Navigation and shortcut help             |
| `i`                      | Application information                  |
| `q`                      | Quit                                     |

## Mouse

| Gesture             | Action                         |
|---------------------|--------------------------------|
| Drag on the page    | Select text                    |
| Double/triple-click | Select a word / a line         |
| Click               | Clear the selection            |
| Scroll wheel        | Turn pages                     |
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
├── layout.rs     page fitting and coordinate conversion
├── footer.rs     ratatui-style shortcut footer
├── dialogs.rs    help and about modals
└── style.rs      stylesheet
```

## License

MIT. See [LICENSE](LICENSE).

Makula links against Poppler, which is licensed under the GPL. Binary
distributions of Makula therefore have to meet Poppler's GPL terms.
