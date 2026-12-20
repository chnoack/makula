# Fedora package for Makula, built by packages/rpm.sh from a tarball of the
# sources. Keep Version in step with Cargo.toml (packages/build.sh checks).
%global debug_package %{nil}

Name:           makula
Version:        0.8.0
Release:        1%{?dist}
Summary:        Preview PDF documents and images
# Makula is MIT; the embedded glyphless font for recognized text is
# Tesseract's, Apache-2.0.
License:        MIT AND Apache-2.0
URL:            https://github.com/chnoack/makula
Source0:        %{name}-%{version}.tar.gz

BuildRequires:  cargo >= 1.92
BuildRequires:  rust >= 1.92
BuildRequires:  pkgconfig(gtk4) >= 4.12
BuildRequires:  pkgconfig(libadwaita-1) >= 1.5
BuildRequires:  pkgconfig(poppler-glib) >= 21.12
BuildRequires:  desktop-file-utils
BuildRequires:  libappstream-glib

# Images: GdkPixbuf loads them with glycin. HEIC also takes HEVC decoding,
# which Fedora leaves to RPM Fusion's libheif-freeworld.
Recommends:     glycin-loaders
# Saving pages as JPEG XL, loaded when used.
Recommends:     libjxl
# Text recognition.
Recommends:     tesseract
Recommends:     tesseract-langpack-eng
Suggests:       tesseract-langpack-deu

%description
A clean, native PDF previewer: one page fills the window on a quiet canvas,
with an optional thumbnail sidebar and no menu bar. It searches, selects and
copies text, deletes, moves and rotates pages, redacts, highlights,
recognizes text in scans with Tesseract, and opens PNG, JPEG, JPEG XL, TIFF
and HEIC images as documents.

%prep
%autosetup

%build
cargo build --release --locked

%install
install -Dm755 target/release/makula %{buildroot}%{_bindir}/makula
install -Dm644 linux/io.github.chnoack.Makula.desktop %{buildroot}%{_datadir}/applications/io.github.chnoack.Makula.desktop
install -Dm644 linux/io.github.chnoack.Makula.metainfo.xml %{buildroot}%{_metainfodir}/io.github.chnoack.Makula.metainfo.xml
install -Dm644 icons/io.github.chnoack.Makula.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.chnoack.Makula.svg

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/io.github.chnoack.Makula.desktop
appstream-util validate-relax --nonet %{buildroot}%{_metainfodir}/io.github.chnoack.Makula.metainfo.xml

%files
%license LICENSE src/ocr/glyphless.LICENSE
%doc README.md
%{_bindir}/makula
%{_datadir}/applications/io.github.chnoack.Makula.desktop
%{_metainfodir}/io.github.chnoack.Makula.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.chnoack.Makula.svg

%changelog
* Sun Dec 20 2026 chnoack <chnoack@users.noreply.github.com> - 0.8.0-1
- First Fedora package
