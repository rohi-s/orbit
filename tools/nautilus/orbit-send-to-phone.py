"""Right-click → Send to phone, as a top-level Nautilus item.

Replaces the Nautilus *script* of the same name, which worked but lived inside the Scripts submenu
because `nautilus-python` was not installed at the time. Both are kept: the script needs no packages
and is the fallback for a machine without the extension.

**The typelib is `Nautilus 4.1`, not 4.0.** `gi.require_version('Nautilus', '4.0')` raises here even
with the package installed, which reads exactly like "nautilus-python is missing" and is not. Fedora
44 ships `Nautilus-4.1.typelib`; the version is tried in descending order below so a future 4.2 needs
no edit.

The daemon is asked which phone to send to rather than that being configured here, so replacing the
handset changes nothing. `/phone` is a public read on loopback — no token, and nothing here actuates.
"""

import gi

for _v in ("4.1", "4.0", "3.0"):
    try:
        gi.require_version("Nautilus", _v)
        break
    except ValueError:
        continue

import json
import urllib.request
from gi.repository import GObject, Nautilus, Gio, GLib

DEST = "dev.orbit.Daemon"
OBJ = "/dev/orbit/Daemon"
IFACE = "dev.orbit.Daemon1"
PHONE_URL = "http://127.0.0.1:1799/phone"


class OrbitSendToPhone(GObject.GObject, Nautilus.MenuProvider):
    def _device_id(self):
        try:
            with urllib.request.urlopen(PHONE_URL, timeout=2) as r:
                d = json.loads(r.read().decode())
            return d.get("device_id") if d.get("seen") else None
        except Exception:
            return None

    def _notify(self, summary, body=""):
        try:
            n = Gio.Notification.new(summary)
            if body:
                n.set_body(body)
            Gio.Application.get_default().send_notification(None, n)
        except Exception:
            # Nautilus extensions do not always have a GApplication to hand. A failed notification
            # must never take the send down with it.
            GLib.spawn_command_line_async(
                "notify-send -a Orbit %s %s" % (GLib.shell_quote(summary), GLib.shell_quote(body)))

    def _send(self, _menu, files):
        device = self._device_id()
        if not device:
            self._notify("No phone connected", "Orbit could not find a paired phone.")
            return
        try:
            bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        except Exception as e:
            self._notify("Orbit is not running", str(e))
            return

        sent = failed = 0
        for f in files:
            path = f.get_location().get_path()
            if not path:
                failed += 1      # a non-local URI; the daemon takes a filesystem path
                continue
            try:
                bus.call_sync(DEST, OBJ, IFACE, "SendFile",
                              GLib.Variant("(ss)", (path, device)),
                              GLib.VariantType("(s)"), Gio.DBusCallFlags.NONE, 15000, None)
                sent += 1
            except Exception:
                failed += 1

        if failed:
            self._notify("Sent %d, failed %d" % (sent, failed), "Check that the phone is connected.")
        else:
            self._notify("Sent to phone", "%d file(s)" % sent)

    def get_file_items(self, files):
        # Folders are excluded rather than shown-and-refused: the transfer plugin takes one file at a
        # time, and a menu item that appears and then always fails is worse than one that is absent.
        usable = [f for f in files if not f.is_directory() and f.get_location().get_path()]
        if not usable:
            return []
        label = "Send to phone" if len(usable) == 1 else "Send %d files to phone" % len(usable)
        item = Nautilus.MenuItem(name="Orbit::SendToPhone", label=label,
                                 tip="Send over Wi-Fi to the phone paired with Orbit")
        item.connect("activate", self._send, usable)
        return [item]
