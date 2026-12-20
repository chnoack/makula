"""Build libadwaita without AppStream: the about window and dialog made from
appdata come out empty, with a warning. Run in the libadwaita source folder."""
import re

for name, ret, new in [
    ("window", "GtkWidget *", "adw_about_window_new ()"),
    ("dialog", "AdwDialog *", "adw_about_dialog_new ()"),
]:
    path = f"src/adw-about-{name}.c"
    s = open(path).read()
    s = s.replace("#include <appstream.h>\n", "")
    # The helper only the appdata reader uses.
    s, n = re.subn(r"static gboolean\nget_release_for_version \(AsRelease.*?\n}\n", "", s, flags=re.S)
    assert n == 1, path
    head = f"{ret}\nadw_about_{name}_new_from_appdata (const char *resource_path,\n"
    start = s.index(head)
    body = s.index("\n{\n", start)
    end = s.index("\n}\n", body)
    s = (s[:body] + "\n{\n  g_warning (\"Built without AppStream: %s is not read\", resource_path);\n"
         f"  (void) release_notes_version;\n  return {new};" + s[end:])
    open(path, "w").write(s)

path = "src/meson.build"
s = open(path).read()
s, n = re.subn(r"appstream_dep = dependency\('appstream',.*?\)\n", "", s, flags=re.S)
assert n == 1
s = s.replace("  appstream_dep,\n", "")
open(path, "w").write(s)
