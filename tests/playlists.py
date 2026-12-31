# SPDX-License-Identifier: GPL-3.0-or-later
"""Run from the repo root with python3 tests/playlists.py (dbus-python and PyGObject)."""
import os
import subprocess
import sys
import tempfile

import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

if len(sys.argv) == 1:
    with tempfile.TemporaryDirectory() as tmp:
        client = tmp + "/playlists"
        flags = subprocess.check_output(["pkg-config", "--cflags", "--libs", "dbus-1"], text=True)
        subprocess.run(["g++", "-std=c++20", "-pthread", "-Iinclude", "-Ibackend",
                        "tests/playlists.cpp", "backend/desktop.cpp", "backend/library.cpp",
                        "backend/mpris.cpp", *flags.split(), "-o", client], check=True)
        subprocess.run(["dbus-run-session", "--", sys.executable, __file__, client],
                       check=True, timeout=30)
    sys.exit()

DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus()
names = [dbus.service.BusName(n, bus, do_not_queue=True) for n in
         ("org.a11y.Bus", "org.a11y.atspi.Registry", "org.mpris.MediaPlayer2.deezer")]
method = dbus.service.method
accessible = "org.a11y.atspi.Accessible"
action = "org.a11y.atspi.Action"
nodes = {}
events = []


def path(key):
    return "/org/a11y/atspi/accessible/" + str(key)


class Node(dbus.service.Object):
    def __init__(self, key, role="section", name="", children=(), **attrs):
        super().__init__(bus, "/org/a11y/bus" if key == "bus" else path(key))
        nodes[key] = self
        self.key, self.role, self.name = key, role, name
        self.children, self.attrs = children, attrs
        self.detached = False

    @method("org.a11y.Bus", out_signature="s")
    def GetAddress(self):
        return os.environ["DBUS_SESSION_BUS_ADDRESS"]

    @method(accessible, out_signature="a(so)")
    def GetChildren(self):
        if self.detached:
            self.detached = False
            raise dbus.exceptions.DBusException("Detached", name="org.freedesktop.DBus.Error.UnknownObject")
        return [(bus.get_unique_name(), path(child)) for child in self.children]

    @method(accessible, out_signature="a{ss}")
    def GetAttributes(self):
        return self.attrs

    @method(accessible, out_signature="s")
    def GetRoleName(self):
        return self.role

    @method(accessible, out_signature="au")
    def GetState(self):
        return [256, 0]

    @method("org.freedesktop.DBus.Properties", in_signature="ss", out_signature="v")
    def Get(self, iface, prop):
        return self.name

    @method("org.a11y.atspi.Hyperlink", in_signature="i", out_signature="s")
    def GetURI(self, index):
        route = "library/playlists" if self.key == "library" else f"playlist/{self.key}"
        return "https://www.deezer.com/en/#/en/" + route

    @method(action, out_signature="a(sss)")
    def GetActions(self):
        return [("", "", "")]

    @method(action, in_signature="i", out_signature="s")
    def GetName(self, index):
        return "jump" if self.role == "link" else "click"

    @method(action, in_signature="i", out_signature="b")
    def DoAction(self, index):
        events.append(self.key)
        if self.key == "library":
            page.children = grid
        elif self.key in (43, 44):
            heading.name = self.name
            if self.key == 43:
                page.children = ["wrapper"]
            else:
                page.children = ["header", "tracks"]
                primary.name = next(labels)
                group.detached = primary.name == "Listen"
        return True


Node("bus")
Node("root", children=["app"])
Node("app", name="deezer-desktop", children=["library", "page"])
Node("library", "link")
grid = ["summary", "cards"]
page = Node("page", children=grid, id="page_content")
Node("summary", children=["title", "count"])
Node("title")
Node("count", name="3")
Node("cards", children=["row42", "row43", "row44"])
for key in (42, 43, 44):
    Node(f"row{key}", children=["cover", f"title{key}"])
    Node(f"title{key}", "heading", children=[key])
    Node(key, "link", "Favourite tracks" if key == 44 else "Same title")
Node("cover")
Node("wrapper", children=["header", "tracks"], id="page_naboo_playlist")
Node("tracks")
Node("header", children=["heading", "actions"])
heading = Node("heading", "heading")
group = Node("actions", children=["first", "second"], **{"class": "chakra-button__group"})
Node("first", children=["primary"])
Node("second", children=["share"])
primary = Node("primary", "button", "Listen")
Node("share", "button", "Share")
labels = iter(["Share", "Listen", "Resume"])

loop = GLib.MainLoop()
client = subprocess.Popen([sys.argv[1]])


def done():
    if client.poll() is None:
        return True
    loop.quit()
    return False


GLib.timeout_add(25, done)
loop.run()
print(events)
assert client.returncode == 0
assert events == [43, "primary", "library", 44, "library", 44, "primary", "library", 44, "primary"]
