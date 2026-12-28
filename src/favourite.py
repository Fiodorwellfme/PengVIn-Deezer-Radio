# SPDX-License-Identifier: GPL-3.0-or-later
"""Inspect the player bar or activate its Favourite tracks button once."""
from collections import deque
import sys
import time
import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, Gio, GLib

owner, track, operation = sys.argv[1:]
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
service = "org.mpris.MediaPlayer2.deezer"
path = "/org/mpris/MediaPlayer2"


def finish(result):
    print(result)
    raise SystemExit


def call(dest, obj, interface, method, signature, *params):
    return bus.call_sync(dest, obj, interface, method, GLib.Variant(signature, params),
                         None, Gio.DBusCallFlags.NO_AUTO_START, 400, None).unpack()[0]


def current():
    if call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
            "GetNameOwner", "(s)", service) != owner:
        finish("changed")
    meta = call(owner, path, "org.freedesktop.DBus.Properties", "Get", "(ss)",
                "org.mpris.MediaPlayer2.Player", "Metadata")
    if meta.get("mpris:trackid") != track:
        finish("changed")
    return meta


def children(node):
    return (node.get_child_at_index(i) for i in range(min(96, node.get_child_count())))


def label(node):
    return (node.get_name() or "").strip().casefold()


add = {"add to favorites", "add to favourites", "add to my favorites", "add to my favourites",
       "add to favorite tracks", "add to favourite tracks", "ajouter aux favoris", "ajouter à mes favoris"}
remove = {x.replace("add to", "remove from") for x in add if x.startswith("add ")}
remove.update({"retirer des favoris", "retirer de mes favoris", "supprimer des favoris"})


def find_player(app):
    # The player is a sibling of the feed. A breadth-first search avoids loading
    # every playlist row and excludes their individual favourite buttons.
    queue = deque([app])
    for _ in range(256):
        if not queue:
            break
        node = queue.popleft()
        if node.get_attributes().get("id") == "page_player":
            return node
        queue.extend(c for c in children(node) if c)
    finish("unavailable")


def find_button(player, meta):
    title = meta.get("xesam:title", "").strip().casefold()
    artists = {a.strip().casefold() for a in meta.get("xesam:artist", []) if a.strip()}
    if not title or not artists:
        finish("unavailable")
    names = set()
    buttons = []
    queue = deque([player])
    for _ in range(160):
        if not queue:
            break
        node = queue.popleft()
        name = label(node)
        names.add(name)
        if name in add | remove and node.get_role() in (Atspi.Role.PUSH_BUTTON, Atspi.Role.TOGGLE_BUTTON):
            buttons.append(node)
        queue.extend(c for c in children(node) if c)
    if queue or len(buttons) != 1 or title not in names or not names & artists:
        finish("unavailable")
    return buttons[0]


meta = current()
pid = call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
           "GetConnectionUnixProcessID", "(s)", owner)
Atspi.set_timeout(250, 400)
# Flatpak uses one bus proxy for the app's MPRIS and accessibility connections.
apps = []
for app in children(Atspi.get_desktop(0)):
    try:
        if app and app.get_process_id() == pid and label(app) == "deezer-desktop":
            apps.append(app)
    except GLib.Error:
        continue  # Another application exited during enumeration.
if len(apps) != 1:
    finish("unavailable")
player = find_player(apps[0])
button = find_button(player, meta)
before = label(button)
if before not in add | remove or not button.get_state_set().contains(Atspi.StateType.ENABLED):
    finish("unavailable")
clicks = [i for i in range(button.get_n_actions()) if button.get_action_name(i) in ("click", "press")]
button.clear_cache()
if len(clicks) != 1 or label(button) != before:
    finish("changed")
current()
if operation == "inspect":
    finish("saved" if before in remove else "unsaved")
if operation != "toggle":
    finish("unavailable")
if not button.do_action(clicks[0]):
    finish("unavailable")
# Never retry an uncertain toggle. A rerender may replace the button object.
for _ in range(6):
    time.sleep(0.15)
    meta = current()
    player.clear_cache()
    button = find_button(player, meta)
    button.clear_cache()
    if before in add and label(button) in remove:
        finish("added")
    if before in remove and label(button) in add:
        finish("removed")
finish("unconfirmed")
