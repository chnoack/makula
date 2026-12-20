#!/bin/bash
# Runs inside the test container (see appimage/test/Dockerfile): checks the
# Makula AppImage at /test/makula.AppImage and exits with the number of
# failed checks.
set -u
failed=0

pass() { echo "  ok    $1"; }
fail() { echo "  FAIL  $1"; failed=$((failed + 1)); }
check() { # description, then a command that succeeds if the check does
	local what=$1
	shift
	if "$@"; then pass "$what"; else fail "$what"; fi
}

echo "== $(. /etc/os-release; echo "$PRETTY_NAME"), glibc $(ldd --version | head -1 | awk '{print $NF}')"
# Unpacked: a container has no FUSE to mount it with.
cd /tmp && /test/makula.AppImage --appimage-extract >/dev/null
export APPDIR=/tmp/squashfs-root

echo "== Libraries"
missing=$(find $APPDIR/usr -type f \( -name '*.so*' -o -path '*/bin/*' \) -exec ldd {} \; 2>/dev/null |
	grep "not found" | sort -u)
check "every library is found" test -z "$missing"
[ -n "$missing" ] && echo "$missing"

echo "== The window, on a headless Wayland display"
export XDG_RUNTIME_DIR=/run/user/0
mkdir -p "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"
weston --backend=headless --socket=wayland-1 --width=1200 --height=1000 >/tmp/weston.log 2>&1 &
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/wayland-1" ] && break; sleep 0.2; done
export WAYLAND_DISPLAY=wayland-1
# No graphics card here: the software renderer avoids warnings about it.
export GSK_RENDERER=cairo

# Everything that talks to Makula over D-Bus shares one session bus.
dbus-run-session -- bash -c '
	failed=0
	pass() { echo "  ok    $1"; }
	fail() { echo "  FAIL  $1"; failed=$((failed + 1)); }
	APP=io.github.chnoack.Makula
	OBJECT=/io/github/chnoack/Makula
	actions() { gdbus call --session --dest $APP --object-path $OBJECT/window/$1 --method org.gtk.Actions.List >/dev/null 2>&1; }
	activate() { gdbus call --session --dest $APP --object-path $OBJECT/window/$1 --method org.gtk.Actions.Activate $2 "[]" "{}" >/dev/null 2>&1; }
	# Presenting takes a document: a window that failed to open its file
	# has none.
	shown() { [[ $(gdbus call --session --dest $APP --object-path $OBJECT/window/$1 --method org.gtk.Actions.Describe present 2>&1) == "((true,"* ]]; }
	loaded() { grep -q "squashfs-root/usr/lib/.*$1" /proc/$pid/maps; }
	run() { $APPDIR/AppRun "$@" >>/tmp/makula.log 2>&1; }

	run /test/lorem-ipsum-sample.pdf &
	for _ in $(seq 60); do actions 1 && break; sleep 0.5; done
	sleep 2
	pid=$(pgrep -nx makula)
	if [ -n "$pid" ] && shown 1; then pass "opens the sample PDF"; else fail "opens the sample PDF"; fi

	# A second start hands its file to the running Makula: a new window.
	window=1
	for image in sample.heic sample.jxl; do
		window=$((window + 1))
		run /test/$image
		sleep 3
		if shown $window; then pass "opens $image"; else fail "opens $image"; fi
	done
	if loaded libpixbufloader-heif.so; then pass "with the bundled HEIF loader"; else fail "with the bundled HEIF loader"; fi
	if loaded libpixbufloader-jxl.so; then pass "with the bundled JPEG XL loader"; else fail "with the bundled JPEG XL loader"; fi
	if loaded libpixbufloader-svg.so; then pass "draws the icons with the bundled SVG loader"; else fail "draws the icons with the bundled SVG loader"; fi

	activate 1 open
	sleep 2
	activate 1 print
	sleep 3
	if kill -0 $pid 2>/dev/null; then pass "opens the Open and Print dialogs"; else fail "opens the Open and Print dialogs"; fi
	if loaded libprintbackend-cups.so; then pass "with the bundled CUPS print backend"; else fail "with the bundled CUPS print backend"; fi

	# What should be the AppImage’s own must not come from the system.
	from_system=$(grep -oE "/usr/lib64/[^ ]+\.so[.0-9]*" /proc/$pid/maps | xargs -rn1 basename | sort -u)
	echo "        from Fedora: $(echo $from_system)"
	own=$(grep -E "^lib(gtk-4|glib-2|gio-2|gobject-2|adwaita-1|poppler|pango|cairo|harfbuzz|gdk_pixbuf|rsvg|jxl|heif|cups)" <<<"$from_system")
	if [ -z "$own" ]; then pass "its own libraries are bundled ones"; else fail "its own libraries are bundled ones: $own"; fi

	kill $pid
	for _ in $(seq 20); do kill -0 $pid 2>/dev/null || break; sleep 0.5; done
	if kill -0 $pid 2>/dev/null; then fail "quits"; else pass "quits"; fi
	exit $failed
'
failed=$((failed + $?))

# Messages from Makula, without those about services a bare container
# lacks: accessibility, the system bus (Avahi printers), dconf.
messages=$(grep -v -e "^$" -e "accessibility bus" -e "avahi printers" -e "dconf" -e "^Terminated" /tmp/makula.log)
check "no warnings from Makula" test -z "$messages"
[ -n "$messages" ] && echo "$messages" | head -20

echo "== $([ $failed -eq 0 ] && echo "All checks passed" || echo "$failed check(s) failed")"
exit $failed
