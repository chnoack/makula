#!/bin/bash
# Runs inside the test container (see flatpak/test/Dockerfile): checks the
# installed Makula Flatpak and exits with the number of failed checks.
set -u
APP=io.github.chnoack.Makula
OBJECT=/io/github/chnoack/Makula
failed=0

pass() { echo "  ok    $1"; }
fail() { echo "  FAIL  $1"; failed=$((failed + 1)); }
check() { # description, then a command that succeeds if the check does
	local what=$1
	shift
	if "$@"; then pass "$what"; else fail "$what"; fi
}

# Flatpak before 1.16 (Ubuntu 24.04) cannot run apps without the system bus,
# which every real system has but a bare container lacks.
mkdir -p /run/dbus && dbus-daemon --system --fork 2>/dev/null

echo "== $(. /etc/os-release; echo "$PRETTY_NAME"), glibc $(ldd --version | head -1 | awk '{print $NF}')"
flatpak list --app --columns=application,version | grep "$APP"

echo "== Text recognition"
langs=$(flatpak run --command=tesseract $APP --list-langs 2>&1)
check "Tesseract has German" grep -qx deu <<<"$langs"
check "Tesseract has English" grep -qx eng <<<"$langs"
pdftoppm -r 150 -f 1 -l 1 -png -singlefile /test/lorem-ipsum-sample.pdf /tmp/page
text=$(flatpak run --filesystem=/tmp --command=tesseract $APP /tmp/page.png stdout -l eng+deu 2>/dev/null)
check "the sample page is recognized" grep -q "Quiet Art of Placeholder Text" <<<"$text"

echo "== The window, on a headless Wayland display"
export XDG_RUNTIME_DIR=/run/user/0
mkdir -p "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"
weston --backend=headless --socket=wayland-1 --width=1200 --height=1000 >/tmp/weston.log 2>&1 &
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/wayland-1" ] && break; sleep 0.2; done
export WAYLAND_DISPLAY=wayland-1

# Everything that talks to Makula over D-Bus shares one session bus.
export APP OBJECT
dbus-run-session -- bash -c '
	failed=0
	pass() { echo "  ok    $1"; }
	fail() { echo "  FAIL  $1"; failed=$((failed + 1)); }
	actions() { gdbus call --session --dest $APP --object-path $OBJECT/window/$1 --method org.gtk.Actions.List >/dev/null 2>&1; }
	# No graphics card here: the software renderer avoids warnings about it.
	run() { flatpak run --filesystem=/test --env=GSK_RENDERER=cairo $APP "$@" >>/tmp/makula.log 2>&1; }

	run /test/lorem-ipsum-sample.pdf &
	for _ in $(seq 60); do actions 1 && break; sleep 0.5; done
	sleep 2
	if pgrep -x makula >/dev/null && actions 1; then pass "opens the sample PDF"; else fail "opens the sample PDF"; fi

	# A second start hands its file to the running Makula: a new window.
	window=1
	for image in sample.heic sample.jxl; do
		window=$((window + 1))
		run /test/$image
		sleep 3
		if actions $window; then pass "opens $image"; else fail "opens $image"; fi
	done
	ocr=$(gdbus call --session --dest $APP --object-path $OBJECT/window/2 --method org.gtk.Actions.Describe ocr 2>&1)
	if [[ $ocr == "((true,"* ]]; then pass "offers OCR for an image"; else fail "offers OCR for an image"; fi

	gdbus call --session --dest $APP --object-path $OBJECT/window/1 --method org.gtk.Actions.Activate quit "[]" "{}" >/dev/null 2>&1
	for _ in $(seq 20); do pgrep -x makula >/dev/null || break; sleep 0.5; done
	if pgrep -x makula >/dev/null; then fail "quits"; else pass "quits"; fi
	exit $failed
'
failed=$((failed + $?))

# Messages from Makula, without those about services a bare container
# lacks (desktop portal, accessibility bus).
messages=$(grep -v -e "^$" -e "portal" -e "accessibility bus" /tmp/makula.log)
check "no warnings from Makula" test -z "$messages"
[ -n "$messages" ] && echo "$messages" | head -20

echo "== $([ $failed -eq 0 ] && echo "All checks passed" || echo "$failed check(s) failed")"
exit $failed
