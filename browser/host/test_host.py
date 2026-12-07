#!/usr/bin/env python3
"""Tests for the helper's allowlist. Run: python3 browser/host/test_host.py

The helper is the process that holds the API token, so `sanitize` is a security boundary and not just
input validation: it is what stops a compromised extension from reaching anything except the two media
routes. The daemon validates the same things again, independently — this checks the outer wall.

No test framework, because this file has to be runnable on a machine that has only python3.
"""

import importlib.util
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("orbit_host", os.path.join(HERE, "orbit-browser-host.py"))
host = importlib.util.module_from_spec(spec)
spec.loader.exec_module(host)


def report(*tabs):
    return {"browser": "firefox", "tabs": list(tabs)}


def tab(**kw):
    return {"tab_id": 1, "status": "Playing", **kw}


class TheOutboundPayloadIsRebuiltNotForwarded(unittest.TestCase):
    def test_unknown_keys_cannot_survive(self):
        # Rebuilt field by field, so an extra key is not filtered out — it is never read.
        out = host.sanitize(report(tab(evil="x", **{"__proto__": "y"})))
        self.assertEqual(set(out), {"browser", "tabs"})
        self.assertEqual(
            set(out["tabs"][0]),
            {
                "tab_id", "url", "site", "title", "artist", "album", "art",
                "status", "position_us", "length_us", "volume", "muted", "can_seek",
            },
        )

    def test_the_daemon_address_is_not_reachable_from_a_message(self):
        # The one thing that makes this a narrow deputy rather than a token-delivery service.
        self.assertEqual(host.DAEMON_HOST, "127.0.0.1")
        self.assertEqual(host.DAEMON_PORT, 1799)
        self.assertEqual(host.PATH_REPORT, "/browser/media")
        self.assertEqual(host.PATH_COMMANDS, "/browser/commands")


class MalformedReportsAreRefused(unittest.TestCase):
    def refuses(self, msg, why):
        with self.assertRaises(ValueError, msg=why):
            host.sanitize(msg)

    def test_an_unknown_browser(self):
        # Decides which MPRIS entry gets superseded, so a typo must not become a new kind.
        self.refuses({"browser": "safari", "tabs": []}, "unknown browser")

    def test_tabs_that_are_not_a_list(self):
        self.refuses({"browser": "firefox", "tabs": {}}, "tabs must be a list")

    def test_a_tab_id_that_is_not_an_integer(self):
        self.refuses(report(tab(tab_id="1")), "string id")
        # True == 1 in Python, which would silently become tab 1.
        self.refuses(report(tab(tab_id=True)), "bool id")

    def test_a_duplicate_tab_id(self):
        # Two players with one id makes command resolution permanently ambiguous.
        self.refuses(report(tab(tab_id=1), tab(tab_id=1, status="Paused")), "duplicate")

    def test_an_unknown_or_missing_status(self):
        self.refuses(report(tab(status="Buffering")), "unknown status")
        self.refuses(report({"tab_id": 1}), "missing status")

    def test_more_tabs_than_the_cap(self):
        self.refuses(
            report(*[{"tab_id": i, "status": "Paused"} for i in range(host.MAX_TABS + 1)]),
            "over the cap",
        )


class NumbersAreClampedRatherThanBelieved(unittest.TestCase):
    def only(self, **kw):
        return host.sanitize(report(tab(**kw)))["tabs"][0]

    def test_nan_and_infinity_become_unknown(self):
        # `video.currentTime` is legitimately NaN before metadata loads and `duration` is Infinity for a
        # live stream. Both mean "not known", which on this wire is 0.
        self.assertEqual(self.only(position_us=float("nan"))["position_us"], 0)
        self.assertEqual(self.only(length_us=float("inf"))["length_us"], 0)
        self.assertIsNone(self.only(volume=float("nan"))["volume"])

    def test_out_of_range_positions_are_clamped(self):
        self.assertEqual(self.only(position_us=-9)["position_us"], 0)
        self.assertEqual(self.only(length_us=9e30)["length_us"], host.MAX_MEDIA_US)

    def test_volume_is_clamped_to_the_wires_range_or_absent(self):
        self.assertEqual(self.only(volume=5)["volume"], 1.0)
        self.assertEqual(self.only(volume=-2)["volume"], 0.0)
        # Absent, not a confident zero: a player with no volume control must not get a slider at 0%.
        self.assertIsNone(self.only()["volume"])


class StringsAreBoundedAndSchemeChecked(unittest.TestCase):
    def only(self, **kw):
        return host.sanitize(report(tab(**kw)))["tabs"][0]

    def test_only_http_urls_survive(self):
        # These are handed to the phone and fed to the daemon's artwork derivation.
        self.assertIsNone(self.only(url="javascript:alert(1)")["url"])
        self.assertIsNone(self.only(art="data:image/png;base64,AAAA")["art"])
        self.assertIsNone(self.only(url="file:///etc/passwd")["url"])
        self.assertEqual(self.only(url="https://example.com/x")["url"], "https://example.com/x")

    def test_a_long_title_is_clipped_on_a_character_boundary(self):
        # A page controls its own <title> and it reaches a phone's lock screen. Clipped rather than
        # refused: a long title is ordinary web content, and losing the player over it is worse.
        clipped = self.only(title="é" * 600)["title"]
        self.assertLessEqual(len(clipped.encode("utf-8")), host.MAX_TEXT)
        self.assertEqual(set(clipped), {"é"}, "clipped mid-character")

    def test_blank_text_becomes_absent_rather_than_an_empty_string(self):
        self.assertIsNone(self.only(title="   ")["title"])
        self.assertIsNone(self.only(title=None)["title"])
        self.assertIsNone(self.only(title=42)["title"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
