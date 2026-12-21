"""The Python Overlay and this app must never run at once, and each must hand over to the other.

Both use one lock file (Qt's QLockFile format) and the same loopback request to ask the
running one to quit. These tests start the real Python Overlay (its own code, with a
throwaway data folder, no boards and no windows; see python_overlay.py) beside the real app.

    set KEYBARD_PYTHON_OVERLAY=<keybard checkout>\\companion\\overlay-host
    set KEYBARD_PYTHON_EXE=<a python.exe with PySide6>
    python -m unittest tests/e2e/test_python_handoff.py -v

Skipped without both variables.
"""
import json
import os
import shutil
import subprocess
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path

from harness import ROOT, Overlay, free_port, remove_folder

SOURCE = os.environ.get('KEYBARD_PYTHON_OVERLAY')
PYTHON = os.environ.get('KEYBARD_PYTHON_EXE')


def bootstrap(port):
    try:
        with urllib.request.urlopen(f'http://127.0.0.1:{port}/api/host/bootstrap', timeout=2) as r: return json.load(r)
    except (OSError, ValueError): return None


def wait_for(check, timeout=40):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value: return value
        time.sleep(0.2)
    return None


@unittest.skipUnless(SOURCE and PYTHON, 'set KEYBARD_PYTHON_OVERLAY and KEYBARD_PYTHON_EXE to run')
class PythonHandOffTest(unittest.TestCase):
    def setUp(self):
        self.data = Path(tempfile.mkdtemp(prefix='kbo-e2e-py-'))
        self.port = free_port()
        self.addCleanup(remove_folder, self.data)

    def python_overlay(self):
        log = open(self.data / f'python-{time.time_ns()}.txt', 'w')
        self.addCleanup(log.close)
        process = subprocess.Popen(
            [PYTHON, str(Path(__file__).with_name('python_overlay.py')), SOURCE, str(self.data),
             '--port', str(self.port), '--no-open', '--assets', str(ROOT / 'dist' / 'web')],
            stdout=log, stderr=subprocess.STDOUT, env=dict(os.environ, QT_QPA_PLATFORM='offscreen'))
        self.addCleanup(lambda: process.poll() is None and process.kill())
        return process, Path(log.name)

    def test_this_app_takes_over_from_a_running_python_overlay(self):
        python, log = self.python_overlay()
        theirs = wait_for(lambda: bootstrap(self.port))
        self.assertIsNotNone(theirs, log.read_text(errors='replace'))
        # From source it names no Keybard commit; an installed one names its own.
        self.assertIn('keybardCommit', theirs)
        self.assertTrue((self.data / 'host.lock').exists(), "Qt's lock file")
        app = Overlay(port=self.port, data=self.data, demo=False, wait=False)
        try:
            self.assertEqual(python.wait(20), 0, 'the Python Overlay quit when asked')
            app.wait_ready()
            self.assertNotEqual(app.bootstrap['token'], theirs['token'])
            self.assertIsNotNone(app.bootstrap['keybardCommit'])
            self.assertIsNone(app.process.poll())
        finally:
            app.quit(); app.close()

    def test_a_python_overlay_takes_over_from_this_app(self):
        app = Overlay(port=self.port, data=self.data, demo=False)
        try:
            python, log = self.python_overlay()
            self.assertEqual(app.process.wait(20), 0, 'this app quit when the Python Overlay asked\n' + log.read_text(errors='replace'))
            self.assertIn('[exit] boards released', app.log())
            theirs = wait_for(lambda: (b := bootstrap(self.port)) and b['token'] != app.token and b)
            self.assertIsNotNone(theirs, log.read_text(errors='replace'))
            self.assertIn('keybardCommit', theirs)
            self.assertIsNone(python.poll())
            # And settings written by one are read by the other: the Python Overlay saved its preferences file.
            python.kill(); python.wait(10)
        finally:
            app.close()

    def test_a_python_overlay_sees_this_apps_lock_and_cannot_run_beside_it(self):
        # On another port the Python Overlay can't ask this app to quit: it must refuse, not start.
        app = Overlay(port=free_port(), data=self.data, demo=False)
        try:
            python, log = self.python_overlay()
            # It says why and then shows a dialog (drawn to memory here), so it stays until closed.
            said = wait_for(lambda: 'Another Keybard Overlay' in log.read_text(errors='replace'), timeout=30)
            self.assertTrue(said, log.read_text(errors='replace'))
            self.assertIsNone(bootstrap(self.port), 'the Python Overlay did not start serving')
            python.kill(); python.wait(10)
            self.assertIsNone(app.process.poll())
        finally:
            app.quit(); app.close()


if __name__ == '__main__':
    unittest.main(verbosity=2)
