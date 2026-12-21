"""The updater against a local feed: which releases count as newer, per channel.

Release builds read feeds over HTTPS only. These tests need a build that also accepts plain
HTTP from the local feed they serve:

    set TAURI_CONFIG={"plugins":{"updater":{"dangerousInsecureTransportProtocol":true}}}
    set CARGO_TARGET_DIR=<another folder>
    cargo build
    set KEYBARD_OVERLAY_UPDATE_TEST_EXE=<that folder>\\debug\\keybard-overlay.exe
    python -m unittest tests/e2e/test_update.py -v

Skipped without the variable. Nothing is downloaded or installed: a check only reads the
feed and says what it would offer. The build under test is version 0.1.0.
"""
import http.server
import json
import os
import threading
import unittest

from harness import Overlay

EXE = os.environ.get('KEYBARD_OVERLAY_UPDATE_TEST_EXE')


class Feed:
    """A loopback server with one update feed, and a count of the requests it got."""

    def __init__(self, feed):
        outer = self
        self.requests = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args): pass

            def do_GET(self):
                outer.requests.append(self.path)
                body = json.dumps(feed).encode()
                self.send_response(200 if feed is not None else 404)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        self.server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f'http://127.0.0.1:{self.server.server_port}/feed.json'

    def close(self): self.server.shutdown(); self.server.server_close()


def feed(version, tag=None):
    entry = dict(signature='not checked until a download', url='http://127.0.0.1:9/setup.exe')
    value = dict(version=version, notes='', pub_date='2026-01-01T00:00:00Z', platforms={'windows-x86_64': entry, 'windows-x86_64-nsis': entry})
    if tag: value['tag'] = tag
    return value


@unittest.skipUnless(EXE, 'set KEYBARD_OVERLAY_UPDATE_TEST_EXE to a build that accepts a local feed')
class UpdateTest(unittest.TestCase):
    def check(self, served, *args):
        """Starts the app on a feed and returns the line its first check logs."""
        server = Feed(served)
        self.addCleanup(server.close)
        app = Overlay('--update-feed', server.url, *args, demo=False, exe=EXE)
        try:
            app.wait_log('[update] channel', timeout=30)
            return next(line for line in app.log().splitlines() if line.startswith('[update] channel')), server
        finally:
            app.quit(); app.cleanup()

    def test_a_newer_full_release_is_offered_by_its_tag(self):
        line, server = self.check(feed('99.1.0', 'v99.1'))
        self.assertIn('available Some("v99.1")', line)
        self.assertEqual(server.requests, ['/feed.json'])

    def test_a_newer_prerelease_is_offered(self):
        line, _ = self.check(feed('0.1.1-x', 'x0.1.1'))
        self.assertIn('available Some("x0.1.1")', line)

    def test_the_prerelease_of_the_installed_release_is_not_newer(self):
        # 0.1.0-x (x0.1) sorts below 0.1.0 (v0.1): someone on the full release is never offered its prerelease.
        line, _ = self.check(feed('0.1.0-x', 'x0.1'))
        self.assertIn('available None, note "Up to date"', line)

    def test_the_same_or_an_older_release_is_not_offered(self):
        for version in ('0.1.0', '0.0.9'):
            line, _ = self.check(feed(version))
            self.assertIn('available None, note "Up to date"', line, version)

    def test_a_feed_that_is_not_published_yet_is_not_an_error(self):
        # Before the first release with this app there is no feed: the site answers 404.
        line, _ = self.check(None)
        self.assertIn('available None, note "No update information yet"', line)

    def test_a_site_that_cannot_be_reached_says_so(self):
        from harness import free_port
        app = Overlay('--update-feed', f'http://127.0.0.1:{free_port()}/feed.json', demo=False, exe=EXE)
        try:
            app.wait_log('[update] channel', timeout=40)
            self.assertIn('available None, note "Could not check for updates"', app.log())
        finally:
            app.quit(); app.cleanup()

    def test_paranoid_mode_never_asks_for_updates(self):
        server = Feed(feed('99.1.0', 'v99.1'))
        self.addCleanup(server.close)
        app = Overlay('--update-feed', server.url, '--paranoid', demo=False, exe=EXE)
        try:
            import time
            time.sleep(4)
            self.assertNotIn('[update]', app.log())
            self.assertEqual(server.requests, [])
        finally:
            app.quit(); app.cleanup()


if __name__ == '__main__':
    unittest.main(verbosity=2)
