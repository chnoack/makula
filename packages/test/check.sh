#!/bin/bash
# Runs in a fresh container of a package's release (see packages/test.sh):
# installs the package at /test/<package> with what it recommends, and
# checks it. EXPECT_HEIC and EXPECT_JXL say whether images of that kind
# can open there (no to check that they fail as expected). Exits with the
# number of failed checks.
set -u
failed=0

pass() { echo "  ok    $1"; }
fail() { echo "  FAIL  $1"; failed=$((failed + 1)); }
check() { # description, then a command that succeeds if the check does
	local what=$1
	shift
	if "$@"; then pass "$what"; else fail "$what"; fi
}

. /etc/os-release
echo "== $PRETTY_NAME"
package=$(ls /test/makula[-_]*.{deb,rpm,pkg.tar.zst} 2>/dev/null | head -1)
echo "== Installing $(basename "$package")"
case "$package" in
*.deb)
	export DEBIAN_FRONTEND=noninteractive
	apt-get update -qq
	apt-get install -y -qq "$package" >/tmp/install.log 2>&1
	installed=$?
	apt-get install -y -qq --no-install-recommends weston dbus libglib2.0-bin procps fonts-dejavu-core >/dev/null 2>&1
	;;
*.rpm)
	dnf install -y -q "$package" >/tmp/install.log 2>&1
	installed=$?
	dnf install -y -q --setopt=install_weak_deps=False weston dbus-daemon glib2 procps-ng google-noto-sans-fonts >/dev/null 2>&1
	;;
*.pkg.tar.zst)
	pacman -Syu --noconfirm -q >/dev/null 2>&1
	pacman -U --noconfirm "$package" >/tmp/install.log 2>&1
	installed=$?
	# What the package names as optional.
	pacman -S --noconfirm --needed -q libheif tesseract tesseract-data-eng weston dbus procps-ng ttf-dejavu >/dev/null 2>&1
	;;
esac
check "installs" test "$installed" -eq 0
[ "$installed" -eq 0 ] || { tail -20 /tmp/install.log; exit 1; }
check "the desktop entry is installed" test -f /usr/share/applications/io.github.chnoack.Makula.desktop
check "the icon is installed" test -f /usr/share/icons/hicolor/scalable/apps/io.github.chnoack.Makula.svg
langs=$(tesseract --list-langs 2>&1)
check "Tesseract with English comes along" grep -qx eng <<<"$langs"

echo "== The window, on a headless Wayland display"
# As in a home folder that has been used: GTK's file chooser warns without.
mkdir -p ~/.config/gtk-3.0 && touch ~/.config/gtk-3.0/bookmarks
export XDG_RUNTIME_DIR=/run/user/0
mkdir -p "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"
weston --backend=headless --socket=wayland-1 --width=1200 --height=1000 >/tmp/weston.log 2>&1 &
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/wayland-1" ] && break; sleep 0.2; done
export WAYLAND_DISPLAY=wayland-1
# No graphics card here: the software renderer avoids warnings about it.
export GSK_RENDERER=cairo
# GTK's own dialogs, not the desktop portal's: the headless display cannot
# name Makula's window to the portal, and GTK then passes a NULL handle
# (a GLib critical).
export GDK_DEBUG=no-portals
export EXPECT_HEIC EXPECT_JXL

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

	makula /test/lorem-ipsum-sample.pdf >>/tmp/makula.log 2>&1 &
	for _ in $(seq 60); do actions 1 && break; sleep 0.5; done
	sleep 2
	pid=$(pgrep -nx makula)
	if [ -n "$pid" ] && shown 1; then pass "opens the sample PDF"; else fail "opens the sample PDF"; fi

	# A second start hands its file to the running Makula: a new window.
	window=1
	for kind in heic jxl; do
		window=$((window + 1))
		makula /test/sample.$kind >>/tmp/makula.log 2>&1
		sleep 3
		expect=EXPECT_${kind^^}
		if [ "${!expect}" = yes ]; then
			if shown $window; then pass "opens sample.$kind"; else fail "opens sample.$kind"; fi
		else
			if shown $window; then fail "sample.$kind opened, though expected not to"
			else pass "sample.$kind does not open here, as expected"; fi
		fi
	done

	activate 1 open
	sleep 2
	activate 1 print
	sleep 3
	if kill -0 $pid 2>/dev/null; then pass "opens the Open and Print dialogs"; else fail "opens the Open and Print dialogs"; fi

	kill $pid
	for _ in $(seq 20); do kill -0 $pid 2>/dev/null || break; sleep 0.5; done
	if kill -0 $pid 2>/dev/null; then fail "quits"; else pass "quits"; fi
	exit $failed
'
failed=$((failed + $?))

# Messages from Makula, without those about what a bare container lacks:
# accessibility, the system bus, dconf, the desktop portal, and the
# sandbox (bubblewrap) glycin decodes images in.
messages=$(grep -v -e "^$" -e "accessibility bus" -e "avahi printers" -e "dconf" -e "portal" \
	-e "Glycin running without sandbox" -e "^Terminated" /tmp/makula.log)
check "no warnings from Makula" test -z "$messages"
[ -n "$messages" ] && echo "$messages" | head -20

echo "== $([ $failed -eq 0 ] && echo "All checks passed" || echo "$failed check(s) failed")"
exit $failed
