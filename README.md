# Makula

<img src="icons/io.github.chnoack.Makula.svg" width="128" height="128" alt="Makula icon" align="right">

A clean, native PDF viewer and editor for Linux and macOS, written in Rust.
Makula shows one page at a time, filling the window, with a quiet header
bar, an optional thumbnail sidebar and no menu bar; it follows the system's
light or dark style, on Wayland and X11.

Besides reading, it edits: delete, move, rotate and insert pages, redact
for good, fill in forms, sign with your handwritten signature, highlight
and mark areas, and recognize the text of scans (OCR). Images open as
pages too. Changes are written back into the PDF.

<img src="screenshots/Makula-screenshot-1.png" width="500" alt="Makula showing a PDF page, with page thumbnails on the left and the shortcut footer at the bottom">

Built with GTK 4, libadwaita and Poppler. Packages for Debian, Ubuntu,
Fedora and Arch (and CachyOS, Manjaro, EndeavourOS), a Flatpak and an
AppImage come with each release: see [Installing](#installing).

## Features

- **Single-page view**: the page fills the window from edge to edge
  (top to bottom for portrait pages), centred on a grey canvas
- **Encrypted PDFs**: a password prompt appears for protected files (it
  asks again if the password is wrong); files with only an owner password
  open directly
- **Page turning**: keyboard, scroll wheel or touchpad, header buttons
- **Thumbnail sidebar** like Preview's: click a thumbnail to go to that
  page, or move through the pages with the arrow keys. Thumbnails are
  rendered lazily in the background, only for the pages on screen
- **Text search**: matches are found as you type and highlighted
  (yellow, the current one orange) with a “3 of 17” count, and you can jump
  to the next or previous match, even after closing the field, turning
  pages and panning zoomed pages as needed. Smart case like vim: a query
  with a capital letter is case-sensitive. Phrases are found across line
  breaks, and words hyphenated at the end of a line without their hyphen.
  Long documents are searched in
  the background, starting at the current page. The search stops after
  10,000 matches (shown as “1 of 10000+”)
- **Zoom** in steps from 10 % to 800 %, fit to page or fit to width (the
  page fills the window horizontally and is scrolled vertically), also with
  the header buttons, Ctrl+scroll and touchpad pinch. Zoomed pages can be
  panned with the arrow keys, the scroll wheel or the touchpad. The header
  shows the page number, zoom level and rotation
- **Rotation** in 90° steps, of the current page or all pages
- **Deleting and reordering pages**: with the thumbnails open, selected
  pages can be deleted, and dragging thumbnails moves their pages (the list
  scrolls when dragging near its edge). Ctrl-click and Shift-click select
  several thumbnails, to rotate or delete them together
- **Inserting pages** (`i`) from other PDFs or images: at the beginning,
  after the current page (or the selected thumbnails), or at the end. Their
  form fields, layers and, in tagged PDFs, their structure come along
- **Redaction** (`x`): drag over areas to remove them for good on saving.
  The text, images and drawings under them are taken out of the file, not
  just covered; where that cannot be done safely, the page is turned into an
  image with the areas blacked out. The result is checked before saving
- **Marking areas** (`a`): drag a rectangle to frame an area with a colored
  border and a light fill, then pick its color; a click on it edits it
  until saved
- **Highlighting** (`h`) the selected text in yellow, written into the page
  on saving
- **Undo** (`u`): the last page deletion, move or insertion, redaction,
  mark, highlight, form entry or text recognition, until the document is
  saved
- **Saving** writes the changes back into the PDF, only if there are any:
  see [Saving](#saving). The title shows “Edited” while changes are
  pending, and closing or quitting asks whether to save
- **Reopens where you left off**: each file opens again at the page,
  zoom and scroll position it was left at. The last 1000 files are kept in
  `~/.local/state/makula/positions` (or under `$XDG_STATE_HOME`); delete
  that file to forget them
- **Two pages side by side** (`2`): pages in pairs, 1–2, 3–4 and so on,
  zoomed, scrolled and turned together. Everything works on both: a click
  on a page makes it the one that selecting, marking, rotating and the
  right-click menu act on
- **Presentation mode** (`f`): the page alone, fitted to the full screen
  on black, without bars or sidebar; arrow keys, `Space`, `Page Down` (as
  presentation remotes send) or a click turn pages, the pointer hides when
  not moved, and `Esc` brings the view back as it was
- **Printing** with the system's print dialog: each page fitted to the
  paper, landscape pages in landscape, and the changes not yet saved
  (redactions too) printed as they will be saved
- **Text selection** with the mouse (drag; double-click for a word,
  triple-click for a line), or of the text of the current page or the
  whole document, highlighted in blue
- **Copy** to the clipboard; mouse selections also go to the primary
  selection for middle-click paste
- **ratatui-style footer** listing the main shortcuts. Every entry is
  clickable, so these commands also work with the mouse. The right side shows
  what is selected
- **Table of contents**: for documents that have one, the sidebar shows it
  next to the thumbnails, as a tree of chapters and sections. A click on an
  entry turns to it (and back again afterwards), and the entry of the page
  shown stays highlighted
- **Filling in forms**: a click ticks a checkbox or chooses a radio
  button; text fields and lists open an editor over the field (Enter or a
  click elsewhere keeps it, Esc does not). Where a form asks for a
  number, a date, a zip code or phone number, or a number in a range, the
  editor says so and keeps only what fits; the form's scripts are read for
  that, never run. Fields show their new values at once, `u` undoes them, and saving writes them into the file as an update
  appended to it, so signatures stay valid. Fields of pages inserted from
  other files are not filled in
- **Signing** (`e`, or `E` for a new signature): your handwritten signature, drawn once on a pad
  with the mouse, a touchpad or a pen, or loaded from a picture (PNG,
  JPEG, TIFF; a scan or a photo will do: its paper is left out and the
  ink cropped), and kept for later documents (in
  `~/.local/share/makula/`, readable only by you). A click
  places it (as wide as the last one), a drag fits it into an area;
  until saved, dragging it moves it, dragging a corner resizes it, and a
  click on it changes its ink (blue or black), draws a new one, or
  deletes it. It is
  saved on the page, as vector strokes or as an image in the ink's
  color, appended to the file. A visible
  signature only, not a digital (certificate) one
- **Attachments**: files embedded in a PDF (an e-invoice's XML, say) are
  listed in the sidebar with their size and description, and each can be
  saved to a file. A toast says when a document has any. Makula never
  opens or runs them
- **Links**: a click on a link turns to the page it points to, scrolled to
  the spot when zoomed in, and back again afterwards; web and mail links
  open in the browser or mail program. The tooltip shows where a link leads
  before following it, and links that would start programs, open local
  files or other documents are not followed
- **Right-click menu** with copy and highlight, selection, zoom, two pages
  and presenting, rotation, inserting, redacting, marking and signing, and
  saving and printing
- **Images** (PNG, JPEG, JPEG XL, TIFF, HEIC) open as documents of one
  page, and can be inserted as pages: see [Opening files](#opening-files)
- **Text recognition (OCR)** with [Tesseract](https://github.com/tesseract-ocr/tesseract),
  for scans: see [Recognizing text](#recognizing-text)
- **Help**: about the app, the open document (its size, and pages,
  encryption and signatures for a PDF or the resolution for an image), all
  shortcuts and mouse gestures in one dialog

## Keyboard

On macOS, `Cmd` takes the place of `Ctrl` in every shortcut below.

| Key                       | Action                                                       |
|---------------------------|--------------------------------------------------------------|
| `Page Down`, `Ctrl+F`     | Next page (also `Space`)                                     |
| `Page Up`, `Ctrl+B`       | Previous page (also `Shift+Space`)                           |
| `↑` `↓`, `j` `k`          | Scroll a zoomed page, turning the page at its ends; turn pages when the page fits; move between pages while the thumbnails are shown |
| `←` `→`                   | Scroll a zoomed page sideways; turn pages when the page fits |
| `Home` / `End`, `g` / `G` | First / last page                                            |
| `b`, `Alt+←`              | Back to where a link was followed from                       |
| `f`                       | Present: full screen on black; `→` / `Space` / click next, `←` previous, `Esc` ends |
| `m`                       | Show / hide the page thumbnails                              |
| `c`                       | Show / hide the table of contents (documents that have one)  |
| `/`                       | Search; `Enter` / `Shift+Enter` for next / previous match    |
| `n` / `N`                 | Next / previous search match                                 |
| `+` / `-`                 | Zoom in / out (also `=`, keypad `+` `-`, `Ctrl++`, `Ctrl+-`) |
| `0`                       | Fit the page to the window (also `Ctrl+0`)                   |
| `w`                       | Toggle between fitting the page's width and the whole page   |
| `2`                       | Two pages side by side (1–2, 3–4, …), or one                 |
| `r` / `l`                 | Rotate the current page (or the selected thumbnails) 90° right / left |
| `R` / `L`                 | Rotate all pages 90° right / left                            |
| `Delete`                  | Delete the pages selected in the thumbnails                  |
| `i`, `Insert`             | Insert the pages of another PDF or images: at the beginning, after the current page (or the selected thumbnails), or at the end |
| `u`                       | Undo the last page deletion, move or insertion, redaction, mark, highlight, form entry or text recognition, until saved (also `Ctrl+Z`) |
| `v`                       | Select the text of the current page                          |
| `V`                       | Select the text of the whole document (also `Ctrl+A`)        |
| `y`                       | Copy the selection (also `Ctrl+C`)                           |
| `h`                       | Highlight the selected text in yellow, written on saving     |
| `Esc`                     | Close the search field, then the thumbnails; then clear the selection and search highlights |
| `o`                       | Open a document or an image (also `Ctrl+O`)                  |
| `t`                       | Recognize text (OCR) with Tesseract                          |
| `x`                       | Redact: drag over an area to remove it for good on saving (`Esc` cancels) |
| `a`                       | Mark: drag to frame an area with a colored border, then pick its color (`Esc` cancels) |
| `e`                       | Sign: click where your signature goes, or drag the area it fills |
| `E`                       | Sign with a new signature: draw or load one in place of the one kept, then place it |
| `s`                       | Save changes into the PDF, if there are any (also `Ctrl+S`)  |
| `S`                       | Save As: new name / folder, optional password, or pages as PNG / JPEG XL images (also `Ctrl+Shift+S`) |
| `p`, `Ctrl+P`             | Print, with the changes not yet saved as they will be saved  |
| `?`                       | Help: about, document, navigation & shortcuts, mouse         |
| `q`                       | Quit, asking to save unsaved changes (also `Ctrl+Q`)         |

## Mouse and touchpad

| Gesture                  | Action                                                   |
|--------------------------|----------------------------------------------------------|
| Drag on the page         | Select text                                              |
| Double / triple click    | Select a word / a line                                   |
| Click on the page        | Clear the selection                                      |
| Click a link             | Follow it: to a page of the document, or open a web or mail address; its tooltip shows where it leads |
| Click a form field       | Tick it, choose it, or type into it (Enter keeps it, Esc does not) |
| Click a mark             | Change its color or delete it (until saved)              |
| Click a signature        | Change its ink, draw a new one, or delete it (until saved) |
| Drag a signature         | Move it; by a corner, resize it (until saved)            |
| Scroll                   | Turn pages; pan when zoomed in (a wheel turns the page at the edge) |
| Shift + wheel            | Pan sideways when zoomed in                              |
| Ctrl (Cmd) + scroll, pinch | Zoom around the pointer                                |
| Click a thumbnail        | Go to that page                                          |
| Click a contents entry   | Go to its chapter or section; the arrow opens and closes it |
| Right-click on the page  | Copy, highlight, select page / all, zoom (incl. fit page / width), two pages, present, rotate page / all pages, insert pages, redact, mark, sign, save, save as, print |
| Ctrl / Shift-click a thumbnail | Add it to the selection / select the range up to it |
| Drag a thumbnail         | Move its page (or all selected pages, in their order): dropped on the upper half of another thumbnail it goes before that page, on the lower half after it |
| Header buttons           | Left: thumbnails, open, save. Right: rotate left / right, zoom out / in, previous / next page |
| Footer entries           | Run the listed command                                   |
| Drop a PDF or image on the window | Open it                                         |

## Opening files

```sh
makula document.pdf            # one window per file: makula a.pdf b.pdf
```

Files can also be opened with `o` or by dropping them on the window. Makula
runs as a single instance: launching it again while it is running opens the
file in a new window of the running instance.

**Images** open too: PNG, JPEG, JPEG XL, TIFF and HEIC (and whatever else
the installed gdk-pixbuf reads; JPEG XL and HEIC need its loaders, as from
glycin). An image becomes a PDF of one page showing it, so zoom, text
recognition, redaction and markups work on it like on any PDF; the page is
as large as the image's resolution says (a 300 dpi scan of an A4 page is an
A4 page), or a pixel a point, at most A4, if it says none. A JPEG goes into
the PDF unchanged, turned as the camera noted; photos stored lossily (HEIC,
JPEG XL) go in as JPEGs of quality 90, other images losslessly. The image
itself is never written over: saving (`s`) asks where to save the PDF, next
to the image by default. Inserting pages (`i`) takes images too, each as a
page of its own.

## Saving

Rotations, a new page order, highlights, marks, signatures, form entries
and recognized text are saved as an incremental update to the PDF (via
[lopdf](https://crates.io/crates/lopdf)): the original bytes stay untouched
and only the new and modified objects are added, so existing digital
signatures stay valid. Deleting pages, inserting pages, redacting and
replacing recognized text rewrite the whole file instead, so what was
removed, and the images and fonts only it used, is really gone from it
rather than just hidden behind an update. In a digitally signed document
that would break the signatures, so Makula asks first.

A new page order replaces the page tree with one flat list of pages; what a page inherited from its old parent nodes
(fonts and other resources, page size, rotation) is copied into the page, so
it looks the same afterwards. Links and bookmarks keep pointing at their
pages wherever they move; those that pointed at a deleted page show the
nearest remaining page instead (the following one, or the one before it at
the end). The new file is first written next to the original and then atomically
replaces it, keeping its permissions and following symlinks. Read-only files
are refused. After saving, the document is reloaded at the same page.

Files are written in the background, so even huge PDFs never freeze the
window: you can keep reading, while rotating, opening and saving wait until
the file is written (a “Saving…” note appears if that takes a moment).
Closing or quitting meanwhile waits for the write to finish.

Encrypted PDFs stay encrypted: the appended update is encrypted with the
file's existing key, so the password needed to open it does not change. When
the file is rewritten, it is encrypted anew with AES-256 and the
same password. A file protected only by an owner password (one that opens
without a password) cannot keep that protection when rewritten, so deleting
pages, inserting and redacting work only through Save As. The
password is kept in memory only while the document is open.

**Save As** (`S`) asks for a file name and folder and offers to encrypt the
PDF with a password (AES-256, entered twice). For an encrypted document the
switch is on and its current password is filled in. Afterwards the window
shows the new file; the original stays as it was. Replacing another existing
file asks first. Without encryption and from an unencrypted source, the copy
keeps the original bytes plus an incremental update, like Save (unless pages
were deleted); otherwise the PDF is written anew (decrypted, or encrypted with the new password).

## Recognizing text

`t` recognizes the text of scanned pages with Tesseract, so it can be
searched, selected and copied. Makula runs the installed `tesseract`
program; only this needs it:

| System        | Packages                                                     |
| ------------- | ------------------------------------------------------------ |
| Arch          | `tesseract tesseract-data-deu tesseract-data-eng`            |
| Debian/Ubuntu | `tesseract-ocr tesseract-ocr-deu tesseract-ocr-eng`          |
| Fedora        | `tesseract tesseract-langpack-deu tesseract-langpack-eng`    |
| macOS         | `brew install tesseract tesseract-lang`                      |

The packages from the [releases](#installing) recommend Tesseract with
English, so it comes along unless recommended packages are left out. The
Flatpak brings its own, with German and English; the AppImage uses the
system's.

A dialog asks for the pages (this page, the selected pages, or all) and the
languages, out of those installed: German and English at first, then the
last chosen until Makula quits. Pages that already have text are skipped,
unless **Replace Existing Text** is on (offered only if a page has text
it could replace: an earlier recognition's). The pages are recognized in the
background, several at once, with their count in a note that can cancel it.
The pages are rendered at 300 dpi for Tesseract, with unsaved redactions
painted in, so what they hide is never read.

The text found can be searched and selected at once, and `u` undoes it as
one change. Saving lays it over its pages as invisible text, each word
stretched over the word in the picture. The text layer is Unicode (a font
whose codes are the characters, with Tesseract's own glyphless font), so
umlauts and other scripts survive copying, and the page looks exactly as
before. Without other changes that rewrite the file, it is appended as an
incremental update. Words under redactions are left out.

Replacing is for scans recognized before: their invisible text is removed
(rewriting the file, so it is really gone), and the page otherwise stays
exactly as it is. Pages with visible text are left out, even with the
switch on: a page is never turned into an image for text recognition.

## Limitations

- Only local files can be saved and printed.
- On Wayland, copied text is owned by Makula: without a clipboard manager it
  is no longer available after Makula quits.

## Installing

Ready-made downloads are on the
[latest release](https://github.com/chnoack/makula/releases/latest), in the
**Assets** list at the bottom of the page (on the overview of all releases,
click “Assets” to unfold it). They are for **x86-64 Linux**. On other
processors (ARM) and on **macOS**, build Makula from source: see
[Building and installing from source](#building-and-installing-from-source).
There is no Windows version.

Pick the file for your system, then install it:

| System | Install the downloaded file with |
|---|---|
| Debian 13, Ubuntu 24.04, Ubuntu 26.04 | `sudo apt install ./makula_*.deb` (the `.deb` for your release) |
| Fedora 44, Fedora 45 | `sudo dnf install ./makula-*.rpm` (the `.rpm` for your release) |
| Arch and Arch-based: CachyOS, EndeavourOS, Manjaro | `sudo pacman -U makula-*.pkg.tar.zst` |
| Any other Linux, with Flatpak | `flatpak install --user makula-*.flatpak` |
| Any other Linux (glibc 2.39 or newer) | `chmod +x Makula-*.AppImage`, then run that file |

Then start Makula from your application launcher, or from a terminal with
`makula document.pdf` (Flatpak: `flatpak run io.github.chnoack.Makula
document.pdf`); the packages and the Flatpak also offer it for opening PDFs
and images in your file manager. The AppImage is started by running the
file itself, and adds no launcher entry.

What each brings: the packages use the system's GTK, libadwaita and Poppler,
and recommend the image loaders and Tesseract (text recognition, English).
The Flatpak runs on the GNOME runtime, which it downloads from Flathub, and
brings Tesseract with German and English; it does not update itself, so
install the next release's file over it. The AppImage bundles everything
but Tesseract. Ubuntu 24.04 has no JPEG XL loader, and on Fedora HEIC
images need `libheif-freeworld` from RPM Fusion.

## Building and installing from source

### Requirements

- Rust 1.92 or newer, best from [rustup](https://rustup.rs): the Rust of
  older distributions (Ubuntu 24.04, Debian 13) is too old
- a C compiler and `pkg-config`
- GTK 4.14, libadwaita 1.5 and poppler-glib 21.12 or newer, with their
  development files
- optional: libjxl (any release from 0.7 on), only to save pages as JPEG XL
  images; Makula loads it then and starts without it

```sh
# Arch / CachyOS
sudo pacman -S --needed base-devel rust gtk4 libadwaita poppler-glib libjxl
# Debian / Ubuntu (and Rust from rustup)
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libpoppler-glib-dev
# Fedora
sudo dnf install gcc pkgconf cargo gtk4-devel libadwaita-devel poppler-glib-devel libjxl
# macOS (Homebrew, with the Xcode Command Line Tools)
brew install rust pkgconf gtk4 libadwaita poppler jpeg-xl
```

To open HEIC and JPEG XL images, and to recognize text, Makula also needs
the image loaders and Tesseract at runtime: see [Opening files](#opening-files)
and [Recognizing text](#recognizing-text).

### Building and running

```sh
cargo run --release -- path/to/document.pdf
cargo test
```

A binary built on one Linux distribution runs on others that have at least
the versions above (and glibc 2.35): Makula uses nothing newer, even when
built against newer libraries. On macOS, GTK uses its native Quartz backend
rather than Wayland, so the window is a regular Mac window; everything else
works the same.

### Installing on Linux

```sh
cargo install --path .
install -Dm644 linux/io.github.chnoack.Makula.desktop ~/.local/share/applications/io.github.chnoack.Makula.desktop
install -Dm644 icons/io.github.chnoack.Makula.svg ~/.local/share/icons/hicolor/scalable/apps/io.github.chnoack.Makula.svg
```

`cargo install` puts the `makula` binary in `~/.cargo/bin`, which is on
`PATH` by default; the desktop entry and icon make Makula show up in
application launchers and as a choice for opening PDFs. After building a
new version, run `cargo install --path .` again and restart Makula.

To uninstall:

```sh
cargo uninstall makula
rm ~/.local/share/applications/io.github.chnoack.Makula.desktop
rm ~/.local/share/icons/hicolor/scalable/apps/io.github.chnoack.Makula.svg
```

### Installing on macOS

`cargo install --path .` works on macOS too, but a bare binary shows a
generic icon in the Dock: the icon comes only with an app bundle.
`scripts/macos-bundle.sh` builds a release binary, renders
`icons/io.github.chnoack.Makula.svg` into an `.icns`, and assembles an
ad-hoc signed `Makula.app` with `macos/Info.plist` (it needs `librsvg`,
which `gtk4` already pulls in):

```sh
./scripts/macos-bundle.sh
open target/release/macos/Makula.app
```

To install it, and still launch it by typing `makula` in a terminal:

```sh
mkdir -p ~/Applications
rm -rf ~/Applications/Makula.app
cp -R target/release/macos/Makula.app ~/Applications/Makula.app

cat > ~/.cargo/bin/makula <<'EOF'
#!/usr/bin/env bash
# Launches the Makula.app bundle (for its Dock icon) instead of running a
# bare binary. Re-created by Makula's own install steps; if you
# `cargo install --path .` again, this gets overwritten with the raw binary
# and needs to be put back.
exec open -a Makula "$@"
EOF
chmod +x ~/.cargo/bin/makula
```

`makula file.pdf` then opens that file through the bundle. To uninstall,
remove both: `rm -rf ~/Applications/Makula.app ~/.cargo/bin/makula`.

## Building the release files

The packages and the AppImage on each release are built in Docker
containers, so they do not depend on the system they are built on; the
Flatpak is built with flatpak-builder against the GNOME runtime. Each is
then tested on fresh containers of the systems it is for. All of it needs
network access, and all but the Flatpak's build needs Docker.

### Packages for Debian, Ubuntu, Fedora and Arch

`packages/build.sh` builds native packages into `target/packages`, each in a
Docker container of the release it is for, against that release's GTK,
libadwaita and Poppler (1–2 MB each):

```sh
packages/build.sh                      # all of them
packages/build.sh ubuntu2404 arch      # some: debian13 ubuntu2404 ubuntu2604 fedora44 fedora45 arch
packages/test.sh                       # installs and checks each on a fresh container
```

| Target       | Package                                   | Built with                       |
|--------------|-------------------------------------------|----------------------------------|
| `debian13`   | `makula_<version>-1~debian13_amd64.deb`    | cargo-deb (`Cargo.toml`)         |
| `ubuntu2404` | `makula_<version>-1~ubuntu24.04_amd64.deb` | cargo-deb                        |
| `ubuntu2604` | `makula_<version>-1~ubuntu26.04_amd64.deb` | cargo-deb                        |
| `fedora44`   | `makula-<version>-1.fc44.x86_64.rpm`       | `packages/makula.spec`           |
| `fedora45`   | `makula-<version>-1.fc45.x86_64.rpm`       | `packages/makula.spec`           |
| `arch`       | `makula-<version>-1-x86_64.pkg.tar.zst`    | `packages/PKGBUILD`, with namcap |

Each depends on the libraries the binary links, and recommends (on Arch:
names as optional) the image loaders for HEIC and JPEG XL, libjxl and
Tesseract with English. What opens differs with what a release has: Ubuntu
24.04 has no JPEG XL image loader, and Fedora leaves the HEVC decoding HEIC
takes to RPM Fusion (`libheif-freeworld`). The version is that of
`Cargo.toml`; `packages/makula.spec` (with its changelog) and
`packages/PKGBUILD` must match it, which the build checks. For the AUR,
`PKGBUILD` takes the release tag's tarball, its checksum filled in with
`updpkgsums` once the tag exists.

On GitHub's release pages, the `~` in the `.deb` names turns into `.`
(`makula_<version>-1.debian13_amd64.deb`): GitHub does not allow it in file
names.

`packages/test.sh` installs each package with what it recommends, opens a
PDF and images in windows on a headless display, the Open and Print dialogs,
and fails on any warning from Makula.

### AppImage

`appimage/build.sh` builds `target/appimage/Makula-<version>-x86_64.AppImage`
(about 27 MB), a single file that runs on Linux distributions from 2024 on
(glibc 2.39 or newer, x86-64):

```sh
appimage/build.sh            # reuses the build container of the last run
appimage/build.sh --fresh    # starts from a new one
./target/appimage/Makula-*-x86_64.AppImage path/to/document.pdf
```

It needs Docker and network access. The build runs in an Ubuntu 24.04
container (`makula-appimage`, kept between runs, so later builds only
rebuild Makula): its libraries are built for any x86-64 processor, and its
GTK 4.14 and libadwaita 1.5 are the oldest Makula takes. Built there,
without what Makula does not use:

- Poppler without NSS, GPGME and curl (validating signatures, loading over
  HTTP), with poppler-data for Chinese, Japanese and Korean text;
- libadwaita without AppStream, which brings curl, LDAP, SSH and more;
- libxml2 without ICU (30 MB of Unicode data);
- libjxl, for its JPEG XL image loader (Ubuntu 24.04 has none).

GTK's CUPS print backend and the HEIF, TIFF and SVG image loaders come from
Ubuntu. The system provides glibc and the C++ runtime, the graphics drivers,
Wayland and X11, fonts (fontconfig, FreeType), libmount and the MIME
database; text recognition uses the system's `tesseract` when it is
installed. The bundled libraries find one another by their RUNPATH, so
`tesseract` runs with the system's own.

To check the AppImage on a fresh Fedora, in Docker:

```sh
appimage/test.sh                                   # the newest in target/appimage
appimage/test.sh --appimage Makula.AppImage --fedora 44
```

It checks that every library is found, opens a PDF and HEIC and JPEG XL
images in windows on a headless display with the bundled image loaders,
opens the Open and Print dialogs with the bundled CUPS backend, and fails
on any warning from Makula. The AppImage bundles Poppler, so passing it on
means meeting the GPL (see [License](#license)).

### Flatpak

`flatpak/io.github.chnoack.Makula.yml` builds Makula as a Flatpak on the
GNOME 51 runtime, with Poppler and Tesseract (and its German and English
models) built in, so it runs the same on any distribution:

```sh
flatpak install flathub org.gnome.Sdk//51 org.freedesktop.Sdk.Extension.rust-stable//26.08 org.flatpak.Builder
flatpak run org.flatpak.Builder --user --install --force-clean build-dir flatpak/io.github.chnoack.Makula.yml
flatpak run io.github.chnoack.Makula
```

The bundle on the releases, `makula-<version>-x86_64.flatpak`, comes from
the test script below: run without `--bundle`, it builds one from the working
copy into `target/flatpak/makula.flatpak`.

Flatpak builds without network access, so `flatpak/cargo-sources.json` lists
the Rust crates to download first. After changing `Cargo.lock`, regenerate
it with `python3 flatpak/cargo-sources.py`.

To check the Flatpak on a fresh Ubuntu LTS, in Docker:

```sh
scripts/test-flatpak-ubuntu.sh                 # builds the Flatpak first
scripts/test-flatpak-ubuntu.sh --bundle makula.flatpak --ubuntu 24.04
```

It installs Makula there with the GNOME runtime from Flathub, checks text
recognition, opens a PDF and images in windows on a headless display, and
quits, failing on any warning from Makula. The first run downloads the
runtime (about 1 GB) into the Docker image; later runs reuse it.

### Checking the dependencies

Before a release, check the dependencies for known vulnerabilities (RustSec),
licenses compatible with MIT, duplicates and their sources
(configured in `deny.toml`):

```sh
cargo install --locked cargo-deny   # once
cargo deny check
```

### Releasing

1. Set the new version in `Cargo.toml` (and `cargo build` for `Cargo.lock`),
   `packages/makula.spec` (with a changelog entry), `packages/PKGBUILD` and
   the `<releases>` of `linux/io.github.chnoack.Makula.metainfo.xml`.
2. Run `cargo clippy`, `cargo test` and `cargo deny check`; commit as
   “Makula <version>”, tag `v<version>` and push both.
3. From the clean tag, build and test everything: `appimage/build.sh`,
   `appimage/test.sh`, `packages/build.sh`, `packages/test.sh`, and
   `scripts/test-flatpak-ubuntu.sh` (then with `--bundle … --ubuntu 24.04`).
4. Fill in the `PKGBUILD`'s checksum for the tag's tarball (`updpkgsums`).
5. Create the GitHub release as a draft with all files and `SHA256SUMS`
   (with the `.deb` names as GitHub shows them), check it, then publish it.

## Security

PDF parsing and rendering happen in the system's Poppler library, so keeping
the system packages up to date matters as much as the Rust dependencies.
Pages, thumbnails and search run on worker threads with their own Poppler
instances, so a hostile PDF (a “PDF bomb” that takes seconds to render) slows
down only that page and never freezes the window.

## Project layout

```
src/
├── main.rs        application entry point
├── viewer/        one document window
│   ├── mod.rs         the window: header bar, canvas, sidebar, footer, actions
│   ├── widgets.rs     widgets built once: header bar, search bar, right-click menu
│   ├── enabled.rs     which commands can run at the moment
│   ├── document.rs    the open PDF, its unsaved edits and undo
│   ├── navigation.rs  page turns, scrolling, zoom, rotation, deleting and moving pages
│   ├── canvas.rs      mouse: text selection, context menu, scroll, pinch
│   ├── tool.rs        what a drag on the page does: select, redact or mark
│   ├── draw.rs        page bitmap, selection, search highlights and unsaved edits
│   ├── find.rs        search bar and incremental search
│   ├── status.rs      what the footer's status and the search bar's label say
│   ├── links.rs       following links, and going back
│   ├── forms.rs       filling in form fields
│   ├── highlight.rs   highlighting the selected text
│   ├── markup.rs      marking areas, and their color popover
│   ├── redact.rs      drawing the areas to redact
│   ├── sign.rs        placing, moving and editing signatures
│   ├── ocr.rs         the text recognition dialog and its progress
│   ├── present.rs     presentation mode
│   ├── print.rs       printing, with the unsaved changes
│   └── files.rs       open, password prompt, save, Save As, close prompt
├── commands.rs    the one table of commands, key bindings and help texts
├── layout.rs      zoom steps, page placement and coordinate conversion
├── rotation.rs    90° page rotation maths
├── render.rs      page rendering (shared by page view and thumbnails)
├── worker.rs      rendering and search threads with their own Poppler instance
├── page.rs        naming a page of a document made of several files
├── positions.rs   where each file was left, to reopen it there
├── sidebar.rs     page thumbnail sidebar, drag and drop of pages
├── contents.rs    the table of contents in the sidebar
├── outline.rs     reading a document's table of contents
├── attachments.rs embedded files, listed in the sidebar
├── selection.rs   selection model and text extraction (Poppler)
├── search.rs      text search and match navigation
├── links.rs       the links on a page and where they lead
├── forms.rs       form fields: reading them and writing their values
├── rules.rs       what a form expects in a text field (numbers, dates, …)
├── highlight.rs   writing highlights into the page
├── markup.rs      writing marks into the page
├── signature.rs   your handwritten signature: drawn, loaded, kept, written
├── redact/        removing what lies under redacted areas, and checking it
├── image.rs       images as PDFs of one page, to open and insert them
├── export.rs      saving pages as PNG or JPEG XL images
├── jxl.rs         JPEG XL encoding with libjxl, loaded when needed
├── save.rs        writing PDFs: incremental updates, rewrites, Save As, encryption (lopdf)
├── save/insert.rs copying the pages of other PDFs in
├── ocr/           text recognition: running Tesseract, the invisible text layer
│                  (glyphless.ttf: Tesseract's glyphless font, Apache-2.0)
├── footer.rs      ratatui-style shortcut footer
├── dialogs.rs     help dialog
└── style.rs       stylesheet
icons/
└── io.github.chnoack.Makula.svg       app icon, shared by the Linux and macOS packaging
linux/
├── io.github.chnoack.Makula.desktop       desktop entry
└── io.github.chnoack.Makula.metainfo.xml  AppStream metadata, for software centers
flatpak/
├── io.github.chnoack.Makula.yml   Flatpak manifest
├── cargo-sources.json             the Rust crates, for the offline Flatpak build
├── cargo-sources.py               writes cargo-sources.json from Cargo.lock
└── test/                          the Ubuntu test: container, checks, sample images
appimage/
├── build.sh                       builds the AppImage in an Ubuntu 24.04 container (Docker)
├── inside.sh                      the build steps, run in that container
├── AppRun                         starts Makula from the AppImage
├── libadwaita-no-appstream.py     builds libadwaita without AppStream
├── test.sh                        checks the AppImage on a fresh Fedora (Docker)
└── test/                          the Fedora test: container and checks
packages/
├── build.sh                       builds the packages, each in its release's container (Docker)
├── deb.sh, rpm.sh, arch.sh        the build steps for each kind, run in those containers
├── makula.spec                    Fedora package
├── PKGBUILD                       Arch package
├── test.sh                        installs and checks each package on a fresh container
└── test/                          the checks run there
macos/
└── Info.plist                        app bundle metadata, used by scripts/macos-bundle.sh
scripts/
├── macos-bundle.sh                   builds and packages the macOS .app bundle
└── test-flatpak-ubuntu.sh            checks the Flatpak on a fresh Ubuntu LTS (Docker)
```

## License

MIT. See [LICENSE](LICENSE).

Makula links against Poppler, which is licensed under the GPL. Binary
distributions of Makula therefore have to meet Poppler's GPL terms.

`src/ocr/glyphless.ttf` is Tesseract's glyphless font, by Google and the
Tesseract authors, under the Apache License 2.0 (see
`src/ocr/glyphless.LICENSE`). Tesseract itself is run as a separate program,
not linked.
