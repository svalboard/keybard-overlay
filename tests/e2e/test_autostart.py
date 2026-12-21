"""Start at login: opt-in from the tray menu, and fully undone when turned off.

This is the one test that writes outside its own folder: turning the entry on adds a value
to the current user's Run key in the registry. The test reads the key first, skips if a
value of the app's is already there (never touching a real setting), turns the entry on and
off again, and in every case removes whatever it added before it finishes.
"""
import os
import unittest
import winreg

from harness import EXE, Overlay

KEYS = (r'Software\Microsoft\Windows\CurrentVersion\Run',
        r'Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run')


def values(path):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path) as key:
            return {winreg.EnumValue(key, i)[0]: winreg.EnumValue(key, i)[1] for i in range(winreg.QueryInfoKey(key)[1])}
    except OSError:
        return {}


def ours(found):
    return {name: value for name, value in found.items() if 'keybard' in name.lower() and 'overlay' in name.lower()}


class AutostartTest(unittest.TestCase):
    def setUp(self):
        self.before = {path: values(path) for path in KEYS}
        if any(ours(found) for found in self.before.values()):
            self.skipTest('a login item for Keybard Overlay already exists; leaving it alone')
        self.addCleanup(self.restore)

    def restore(self):
        for path in KEYS:
            for name in set(values(path)) - set(self.before[path]):
                with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path, 0, winreg.KEY_SET_VALUE) as key:
                    winreg.DeleteValue(key, name)
        for path in KEYS:
            assert set(values(path)) == set(self.before[path]), f'{path} was not restored'

    def test_start_at_login_is_off_until_chosen_and_leaves_nothing_behind(self):
        app = Overlay(demo=False, env=dict(KEYBARD_OVERLAY_TEST_AUTOSTART='1'))
        try:
            # Starting the app adds nothing.
            self.assertEqual(ours(values(KEYS[0])), {})
            app.menu('autostart')
            app.wait_log('[autostart] Some(true)')
            added = ours(values(KEYS[0]))
            self.assertEqual(len(added), 1, added)
            command = next(iter(added.values()))
            # The program's path is quoted: its folder has a space in it.
            self.assertEqual(command.lower(), f'"{str(EXE).lower()}" --no-open')
            self.assertIn('--no-open', command, 'a login start stays in the tray: no browser tab')
            self.assertNotIn('--offscreen', command)
            app.menu('autostart')
            app.wait_log('[autostart] Some(false)')
            self.assertEqual(ours(values(KEYS[0])), {})
            self.assertEqual(ours(values(KEYS[1])), {})
        finally:
            app.quit(); app.cleanup()

    def test_a_paranoid_overlay_never_offers_it(self):
        app = Overlay('--paranoid', demo=False, env=dict(KEYBARD_OVERLAY_TEST_AUTOSTART='1'))
        try:
            app.menu('autostart')
            import time
            time.sleep(1)
            self.assertNotIn('[autostart]', app.log())
            self.assertEqual(ours(values(KEYS[0])), {})
        finally:
            app.quit(); app.cleanup()


if __name__ == '__main__':
    unittest.main(verbosity=2)
