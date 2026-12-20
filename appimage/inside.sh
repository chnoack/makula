#!/bin/bash
# Build the Makula AppImage. Runs inside an Ubuntu 24.04 container (see
# appimage/build.sh) with the repository at /src and the output folder at
# /out. Ubuntu 24.04 brings glibc 2.39 and generic x86-64 code, so the
# AppImage runs on distributions from 2024 on; its GTK 4.14 and libadwaita
# 1.5 are the oldest Makula takes.
#
# Stripped of what Makula does not use:
# - Poppler without NSS, GPGME (validating signatures) and curl (loading
#   over HTTP);
# - libadwaita without AppStream (its about window read from appdata),
#   which brings curl, LDAP, SSH, systemd and more;
# - libxml2 without ICU (30 MB of Unicode data), for librsvg's icons.
# GTK's CUPS print backend stays. libjxl is built here for its image loader
# (Ubuntu 24.04 has none), and serves saving JPEG XL too. tesseract is the
# system's: Makula runs it for text recognition when it is there.
set -euo pipefail

PREFIX=/opt/makula
BUILD=/build
APPDIR=$BUILD/AppDir
ARCH_LIB=/usr/lib/x86_64-linux-gnu
POPPLER=26.12.0
POPPLER_SHA=1c15f3b4ce790e30bc3c4d32d98efb068a4d48701820ea377d257ced083be024
POPPLER_DATA=0.4.12
POPPLER_DATA_SHA=c835b640a40ce357e1b83666aabd95edffa24ddddd49b8daff63adb851cdab74
JXL=0.13.0
JXL_SHA=24d18c9af2d1f5a17730b3f8d3f70a5c16e5ac303f5d9d5fe9dc00cf7ca82af2
export DEBIAN_FRONTEND=noninteractive
mkdir -p $BUILD
cd $BUILD

step() { echo "==> $*"; }
fetch() { # url, sha256[, file name]
	local file=${3:-${1##*/}}
	[ -f "$file" ] || curl -sSfL -o "$file" "$1"
	echo "$2  $file" | sha256sum -c --quiet -
}

if [ ! -f $BUILD/.deps ]; then
	step "Installing the build dependencies"
	sed -i "s/^Types: deb$/Types: deb deb-src/" /etc/apt/sources.list.d/ubuntu.sources
	apt-get update -qq
	apt-get install -y -qq build-essential cmake ninja-build meson pkg-config curl \
		ca-certificates xz-utils file patchelf python3 autoconf automake libtool \
		libgtk-4-dev libcairo2-dev libfreetype-dev libfontconfig-dev libjpeg-dev \
		libpng-dev libtiff-dev libopenjp2-7-dev liblcms2-dev libglib2.0-dev zlib1g-dev \
		liblzma-dev libbrotli-dev libhwy-dev heif-gdk-pixbuf libheif-plugin-libde265 librsvg2-common \
		adwaita-icon-theme dconf-gsettings-backend >/dev/null
	apt-get build-dep -y -qq libadwaita-1 >/dev/null
	touch $BUILD/.deps
fi
if [ ! -x ~/.cargo/bin/cargo ]; then
	step "Installing Rust"
	curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal >/dev/null
fi

if [ ! -f $PREFIX/lib/libpoppler-glib.so.8 ]; then
	step "Building Poppler $POPPLER"
	fetch https://poppler.freedesktop.org/poppler-$POPPLER.tar.xz $POPPLER_SHA
	rm -rf poppler-$POPPLER poppler-build
	tar xf poppler-$POPPLER.tar.xz
	# Its data folder is fixed when it is built: let POPPLER_DATADIR say
	# where it is instead, for wherever the AppImage is mounted.
	python3 - poppler-$POPPLER/poppler/GlobalParams.cc <<-'EOF'
		import sys
		path = sys.argv[1]
		s = open(path).read()
		old = "std::string dataRoot = !popplerDataDir.empty() ? popplerDataDir : std::string { POPPLER_DATADIR };"
		new = ('const char *envDataDir = getenv("POPPLER_DATADIR");\n'
		       "    std::string dataRoot = !popplerDataDir.empty() ? popplerDataDir"
		       " : (envDataDir && *envDataDir) ? std::string { envDataDir } : std::string { POPPLER_DATADIR };")
		assert s.count(old) == 1, "Poppler's data folder lookup changed"
		open(path, "w").write(s.replace(old, new))
	EOF
	cmake -S poppler-$POPPLER -B poppler-build -G Ninja -Wno-dev \
		-DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=$PREFIX -DCMAKE_INSTALL_LIBDIR=lib \
		-DENABLE_GLIB=ON -DENABLE_UTILS=OFF -DENABLE_CPP=OFF -DENABLE_QT5=OFF -DENABLE_QT6=OFF \
		-DENABLE_BOOST=OFF -DENABLE_NSS3=OFF -DENABLE_GPGME=OFF -DENABLE_LIBCURL=OFF \
		-DENABLE_GOBJECT_INTROSPECTION=OFF -DENABLE_GTK_DOC=OFF -DBUILD_GTK_TESTS=OFF \
		-DBUILD_CPP_TESTS=OFF -DBUILD_MANUAL_TESTS=OFF >/dev/null
	ninja -C poppler-build install >/dev/null

	fetch https://poppler.freedesktop.org/poppler-data-$POPPLER_DATA.tar.gz $POPPLER_DATA_SHA
	rm -rf poppler-data-$POPPLER_DATA pd-build
	tar xf poppler-data-$POPPLER_DATA.tar.gz
	cmake -S poppler-data-$POPPLER_DATA -B pd-build -DCMAKE_INSTALL_PREFIX=$PREFIX >/dev/null
	cmake --install pd-build >/dev/null
fi

if [ ! -f $PREFIX/lib/libjxl.so.${JXL%.*} ]; then
	step "Building libjxl $JXL"
	fetch https://github.com/libjxl/libjxl/archive/refs/tags/v$JXL.tar.gz $JXL_SHA libjxl-$JXL.tar.gz
	rm -rf libjxl-$JXL jxl-build
	tar xf libjxl-$JXL.tar.gz
	# The library and its image loader, with Ubuntu's Brotli, Highway and
	# Little CMS.
	cmake -S libjxl-$JXL -B jxl-build -G Ninja -Wno-dev \
		-DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=$PREFIX -DCMAKE_INSTALL_LIBDIR=lib \
		-DBUILD_TESTING=OFF -DJPEGXL_ENABLE_TOOLS=OFF -DJPEGXL_ENABLE_DOXYGEN=OFF \
		-DJPEGXL_ENABLE_MANPAGES=OFF -DJPEGXL_ENABLE_BENCHMARK=OFF -DJPEGXL_ENABLE_EXAMPLES=OFF \
		-DJPEGXL_ENABLE_JNI=OFF -DJPEGXL_ENABLE_SJPEG=OFF -DJPEGXL_ENABLE_OPENEXR=OFF \
		-DJPEGXL_ENABLE_JPEGLI=OFF -DJPEGXL_ENABLE_SKCMS=OFF -DJPEGXL_ENABLE_TRANSCODE_JPEG=OFF \
		-DJPEGXL_FORCE_SYSTEM_BROTLI=ON -DJPEGXL_FORCE_SYSTEM_HWY=ON -DJPEGXL_FORCE_SYSTEM_LCMS2=ON \
		-DJPEGXL_ENABLE_PLUGINS=ON -DJPEGXL_ENABLE_PLUGIN_GDKPIXBUF=ON \
		-DJPEGXL_ENABLE_PLUGIN_GIMP210=OFF -DJPEGXL_ENABLE_PLUGIN_MIME=OFF >/dev/null
	ninja -C jxl-build install >/dev/null
fi

if [ ! -f $PREFIX/lib/libadwaita-1.so.0 ]; then
	step "Building libadwaita without AppStream"
	rm -rf libadwaita-1-* adw-build
	apt-get source -qq libadwaita-1 >/dev/null 2>&1
	(cd libadwaita-1-*/ && python3 /src/appimage/libadwaita-no-appstream.py)
	meson setup adw-build libadwaita-1-*/ --prefix=$PREFIX --libdir=lib --buildtype=release \
		-Dintrospection=disabled -Dvapi=false -Dtests=false -Dexamples=false -Dgtk_doc=false >/dev/null
	ninja -C adw-build install >/dev/null
fi

if [ ! -f $PREFIX/lib/libxml2.so.2 ]; then
	step "Building libxml2 without ICU"
	rm -rf libxml2-*/
	apt-get source -qq libxml2 >/dev/null 2>&1
	(
		cd libxml2-*/
		autoreconf -fi >/dev/null 2>&1
		./configure -q --prefix=$PREFIX --libdir=$PREFIX/lib --without-icu --without-python \
			--without-debug --without-history --with-lzma --with-zlib >/dev/null
		make -s -j"$(nproc)" >/dev/null 2>&1
		make -s install >/dev/null 2>&1
	)
fi
if readelf -d $PREFIX/lib/libxml2.so.2 | grep -q icu; then
	echo "error: libxml2 still uses ICU" >&2
	exit 1
fi

step "Building Makula"
rm -rf makula && mkdir makula
(cd /src && tar cf - --exclude=./target --exclude=./.git .) | tar xf - -C makula
(cd makula && PKG_CONFIG_PATH=$PREFIX/lib/pkgconfig ~/.cargo/bin/cargo build --release --locked --quiet)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' makula/Cargo.toml | head -1)

step "Assembling the AppDir"
rm -rf $APPDIR
mkdir -p $APPDIR/usr/bin $APPDIR/usr/lib $APPDIR/usr/share
install -m755 makula/target/release/makula $APPDIR/usr/bin/makula
install -m755 /src/appimage/AppRun $APPDIR/AppRun
id=io.github.chnoack.Makula
install -Dm644 /src/linux/$id.desktop $APPDIR/usr/share/applications/$id.desktop
install -Dm644 /src/linux/$id.metainfo.xml $APPDIR/usr/share/metainfo/$id.appdata.xml
install -Dm644 /src/icons/$id.svg $APPDIR/usr/share/icons/hicolor/scalable/apps/$id.svg
ln -s usr/share/applications/$id.desktop $APPDIR/$id.desktop
ln -s usr/share/icons/hicolor/scalable/apps/$id.svg $APPDIR/$id.svg
ln -s $id.svg $APPDIR/.DirIcon

# Modules the libraries load by path, each where the AppRun's variables
# point.
modules=$APPDIR/usr/lib
install -Dm755 -t $modules/gtk-4.0/4.0.0/printbackends \
	$ARCH_LIB/gtk-4.0/4.0.0/printbackends/libprintbackend-{cups,file}.so
install -Dm755 -t $modules/gdk-pixbuf-2.0/2.10.0/loaders \
	$ARCH_LIB/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-{svg,tiff,heif}.so
install -Dm755 -t $modules/gdk-pixbuf-2.0/2.10.0/loaders \
	$PREFIX/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-jxl.so
install -Dm755 -t $modules/libheif/plugins $ARCH_LIB/libheif/plugins/libheif-libde265.so
install -Dm755 -t $modules/gio/modules $ARCH_LIB/gio/modules/libdconfsettings.so

cp -r $PREFIX/share/poppler $APPDIR/usr/share/
mkdir -p $APPDIR/usr/share/glib-2.0/schemas
cp /usr/share/glib-2.0/schemas/org.gtk.gtk4.Settings.*.gschema.xml $APPDIR/usr/share/glib-2.0/schemas/
glib-compile-schemas $APPDIR/usr/share/glib-2.0/schemas
# The icon theme, but the cursors: the system's are used.
mkdir -p $APPDIR/usr/share/icons/Adwaita
(cd /usr/share/icons/Adwaita && cp -r index.theme 16x16 scalable symbolic symbolic-up-to-32 $APPDIR/usr/share/icons/Adwaita/)
gtk4-update-icon-cache -q -f $APPDIR/usr/share/icons/Adwaita
gtk4-update-icon-cache -q -f -t $APPDIR/usr/share/icons/hicolor

step "Bundling the libraries"
# Left to the system: the C and C++ runtimes, the graphics drivers' and
# display servers' libraries, fonts (fontconfig and FreeType read the
# system's own configuration), and libmount, which reads the system's
# mount table its own way (an older one watches /run/mount/utab.lock,
# which newer systems keep from users: GIO warns).
excluded='^(ld-linux|libc|libm|libdl|libpthread|librt|libresolv|libutil|libstdc\+\+|libgcc_s|libGL|libEGL|libGLX|libGLdispatch|libOpenGL|libdrm|libgbm|libX11|libX11-xcb|libxcb|libXau|libXdmcp|libwayland-[a-z]+|libfontconfig|libfreetype|libz|libexpat|libmount|libblkid)\.so'
elves=$(find $APPDIR/usr -type f -name '*.so' -o -type f -path '*/bin/*')
LD_LIBRARY_PATH=$PREFIX/lib ldd $elves 2>/dev/null |
	awk '/=>/ && $3 ~ /^\// {print $1, $3}' | sort -u |
	while read -r name path; do
		[[ $name =~ $excluded ]] && continue
		cp -L "$path" $APPDIR/usr/lib/"$name"
	done
# Loaded only when saving JPEG XL, by name: not among the above.
cp -L $PREFIX/lib/libjxl_threads.so.${JXL%.*} $APPDIR/usr/lib/
if LD_LIBRARY_PATH=$APPDIR/usr/lib ldd $elves $APPDIR/usr/lib/*.so* 2>/dev/null | grep "not found"; then
	echo "error: libraries missing" >&2
	exit 1
fi

# Each finds the others from where it is.
find $APPDIR/usr -type f \( -name '*.so*' -o -path '*/bin/*' \) | while read -r elf; do
	chmod u+w "$elf"
	strip --strip-unneeded "$elf"
	rel=$(realpath --relative-to="$(dirname "$elf")" $APPDIR/usr/lib)
	patchelf --set-rpath "\$ORIGIN/$rel" "$elf"
done

# The image loaders' list, with their paths for the AppRun to fill in.
LD_LIBRARY_PATH=$APPDIR/usr/lib $ARCH_LIB/gdk-pixbuf-2.0/gdk-pixbuf-query-loaders \
	$modules/gdk-pixbuf-2.0/2.10.0/loaders/*.so |
	sed "s|$APPDIR|@APPDIR@|g" >$modules/gdk-pixbuf-2.0/2.10.0/loaders.cache.in
for type in image/heif image/jxl image/tiff image/svg; do
	grep -q "\"$type" $modules/gdk-pixbuf-2.0/2.10.0/loaders.cache.in ||
		{ echo "error: no image loader for $type" >&2; exit 1; }
done

step "Packing the AppImage"
if [ ! -x $BUILD/appimagetool ]; then
	curl -sSfL -o $BUILD/appimagetool \
		https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
	chmod +x $BUILD/appimagetool
fi
out=/out/Makula-$version-x86_64.AppImage
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 $BUILD/appimagetool --no-appstream $APPDIR "$out" >$BUILD/appimagetool.log 2>&1 ||
	{ tail -20 $BUILD/appimagetool.log; exit 1; }
chown "$(stat -c %u:%g /out)" "$out"
echo "$out: $(du -h "$out" | cut -f1), $(du -sh $APPDIR | cut -f1) unpacked"
