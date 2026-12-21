"""End-to-end tests with a real Svalboard, read-only and off-screen.

    set KEYBARD_OVERLAY_TEST_SERIAL=sval:XXXXXXXXXXXXXXXX
    python -m unittest tests/e2e/test_board.py -v

Only the board with that USB serial is ever opened, by this test and by the app it starts
(`--only-serial`). Nothing is written to the board: every request is one of the read
commands on the Overlay's allowlist. Without the variable, or with the board unplugged, the
tests are skipped.

The first test reads the board with the Python Overlay's own code and expects the app to
have read exactly the same layout, so the two can't drift apart. It needs the Python
Overlay's source (KEYBARD_PYTHON_OVERLAY, a `companion/overlay-host` folder) and the `hid`
module; without them only that test is skipped.
"""
import json
import os
import sys
import time
import unittest
from pathlib import Path

from harness import Overlay

SERIAL = os.environ.get('KEYBARD_OVERLAY_TEST_SERIAL')
PYTHON_OVERLAY = os.environ.get('KEYBARD_PYTHON_OVERLAY')
SHOTS = os.environ.get('KEYBARD_OVERLAY_SHOTS')


def python_reading(serial):
    """The serialized board as the Python Overlay reads it, or None when it can't be asked."""
    if not PYTHON_OVERLAY or not Path(PYTHON_OVERLAY, 'keybard_host').is_dir(): return None
    sys.path.insert(0, PYTHON_OVERLAY)
    try:
        import hid
        from keybard_host.device.protocol import SvalReader, candidates
        from keybard_host.state import serialize_profile
    except ImportError:
        return None
    finally:
        sys.path.remove(PYTHON_OVERLAY)
    matches = [d for d in candidates(hid) if d.get('serial_number') == serial]
    if len(matches) != 1: return None
    device = hid.device()
    device.open_path(matches[0]['path'])
    try:
        reader = SvalReader(device)
        version, uid = reader.info()
        board = serialize_profile(reader.read_profile(uid))
        snapshot = reader.layer_snapshot()
        return dict(board=json.loads(json.dumps(board)), version=version, flags2=reader.feature_flags2,
                    modifiers=snapshot.modifiers is not None, product=matches[0].get('product_string'))
    finally:
        device.close()


@unittest.skipUnless(SERIAL, 'set KEYBARD_OVERLAY_TEST_SERIAL to the test board to run')
class BoardTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.reference = python_reading(SERIAL)
        cls.app = Overlay('--show-pointing', serials=(SERIAL,), demo=False)
        try:
            cls.state = cls.app.until(lambda: (s := cls.app.state())['board'] and s['valid'] and s, timeout=20, what='board read')
        except TimeoutError as e:
            cls.app.quit(); cls.app.cleanup()
            raise unittest.SkipTest(f'the test board did not connect: {e}')
        cls.page = cls.app.page('hostOverlay')

    @classmethod
    def tearDownClass(cls):
        code = cls.app.quit()
        log = cls.app.log()
        cls.app.cleanup()
        assert code == 0 and '[exit] boards released' in log, log

    def test_01_the_layout_read_matches_the_python_overlay(self):
        if self.reference is None: self.skipTest('the Python Overlay or the hid module is not available')
        mine, theirs = dict(self.state['board']), dict(self.reference['board'])
        # The Host shows the USB product name; the profile's own name is the definition's.
        self.assertEqual(mine.pop('name'), self.reference['product'] or theirs['name'])
        theirs.pop('name')
        self.assertEqual(set(mine), set(theirs))
        for field in sorted(mine):
            self.assertEqual(mine[field], theirs[field], field)

    def test_02_one_board_is_listed_ready_and_shown(self):
        state = self.state
        self.assertEqual([(b['serial'], b['ready'], b['keys']) for b in state['boards']], [(SERIAL, True, True)])
        self.assertEqual(state['selectedDevice'], state['boards'][0]['id'])
        self.assertEqual(state['follow'], 'auto')
        self.assertTrue(state['status'].startswith('Connected · Sval v3 · layout read from board'), state['status'])
        self.assertIsNotNone(state['default'], 'released firmware reports its default layers')
        # The first held-key read follows the first layer read.
        self.app.until(lambda: self.app.state()['matrixAvailable'] is True, what='held keys readable')
        self.assertEqual(self.app.state()['pressed'], [], 'nobody is holding a key')
        self.assertIn(state['modifiersFromBoard'], (True, False))
        if state['modifiersFromBoard']:
            self.assertEqual(set(state['modifiers']), {'shift', 'capsLock', 'altgr'})

    def test_03_key_positions_labels_and_layer_names_come_from_the_board(self):
        board = self.state['board']
        self.assertGreaterEqual(len(board['keymap']), 1)
        self.assertTrue(all(len(layer) == 60 for layer in board['keymap']))
        self.assertIn(len(board['keylayout']), (52, 56, 60), 'five-key or six-key finger clusters, plus thumbs')
        for key in board['keylayout'].values():
            self.assertEqual(set(key), {'row', 'col', 'x', 'y', 'w', 'h'})
        self.assertEqual(len(board['cosmetic']['layer']), len(board['keymap']))
        used = {str(code) for layer in board['keymap'] for code in layer}
        self.assertEqual(set(board['trainerLabels']), used, 'a label for every keycode in use')
        self.assertRegex(board['uid'], r'^\d+$')

    def test_04_the_overlay_draws_every_key_of_this_board(self):
        keys = len(self.state['board']['keylayout'])
        self.page.wait_for("n => document.querySelectorAll('.trainer-key-legend').length === n", keys, timeout=20)
        if SHOTS:
            Path(SHOTS).mkdir(parents=True, exist_ok=True)
            self.page.screenshot(Path(SHOTS) / 'overlay-board.png')

    def test_05_layer_state_is_read_fast_and_stays_fresh(self):
        # Shown and valid for two seconds: the layer state arrives well inside the 0.6 s staleness limit.
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            state = self.app.state()
            self.assertTrue(state['valid'], state['status'])
            time.sleep(0.1)

    def test_06_pointing_devices_are_reported_and_their_motion_reaches_the_page(self):
        pointing = self.state['board']['pointing']
        kinds = {side: kind for side, kind in pointing.items() if kind}
        if not kinds: self.skipTest('this board reports no pointing device')
        seen = self.page.evaluate("""() => new Promise(resolve => {
            let count = 0, last = null;
            const on = e => { count++; last = e.detail; };
            window.addEventListener('keybard-host-pointing', on);
            setTimeout(() => { window.removeEventListener('keybard-host-pointing', on); resolve({count, last}); }, 1500);
        })""")
        self.assertGreater(seen['count'], 30, 'read about 60 times a second while drawn')
        for side in kinds:
            self.assertIs(seen['last'][side]['valid'], True, side)
        self.assertEqual(self.app.state()['pointingLook']['gloss'], 1.0)

    def test_07_reload_reads_the_layout_again_and_refresh_keeps_it_on_show(self):
        app = self.app
        revision = app.state()['layoutRevision']
        self.assertEqual(app.post('/api/host/command', dict(op='refresh'))[0], 202)
        app.until(lambda: app.state()['layoutRevision'] > revision, timeout=15, what='refreshed')
        self.assertIn('layout refreshed from board', app.until(lambda: 'refreshed' in app.state()['status'] and app.state()['status'], what='status'))
        revision = app.state()['layoutRevision']
        app.menu('reload')
        app.until(lambda: app.state()['layoutRevision'] > revision and app.state()['valid'], timeout=15, what='reloaded')

    def test_08_disconnect_lets_go_of_the_board_and_choosing_it_brings_it_back(self):
        app = self.app
        board = app.state()['boards'][0]['id']
        self.assertEqual(app.post('/api/host/command', dict(op='disconnect'))[0], 202)
        state = app.until(lambda: (s := app.state())['paused'] and s, what='paused')
        self.assertEqual((state['boards'], state['status'], state['board']), ([], 'Disconnected by user', None))
        time.sleep(3)  # a scan passes: still paused, the board is not reopened
        self.assertEqual(app.state()['boards'], [])
        self.assertEqual(app.post('/api/host/command', dict(op='connect', id=board))[0], 202)
        state = app.until(lambda: (s := app.state())['valid'] and s['board'] and s, timeout=20, what='reconnected')
        self.assertEqual(state['follow'], board, 'pinned to the chosen board')
        app.post('/api/host/command', dict(op='connect', id='auto'))
        self.assertEqual(app.until(lambda: app.state()['follow'] == 'auto' and 'auto', what='automatic again'), 'auto')


if __name__ == '__main__':
    unittest.main(verbosity=2)


SECOND = os.environ.get('KEYBARD_OVERLAY_TEST_SERIAL_2')


@unittest.skipUnless(SERIAL and SECOND, 'set KEYBARD_OVERLAY_TEST_SERIAL and KEYBARD_OVERLAY_TEST_SERIAL_2 to two test boards to run')
class TwoBoardsTest(unittest.TestCase):
    """Two real boards at once: both are read, one is shown, and either can be chosen."""

    @classmethod
    def setUpClass(cls):
        cls.app = Overlay(serials=(SERIAL, SECOND), demo=False)
        try:
            cls.app.until(lambda: len([b for b in cls.app.state()['boards'] if b['ready']]) == 2, timeout=30, what='both boards read')
        except TimeoutError as e:
            cls.app.quit(); cls.app.cleanup()
            raise unittest.SkipTest(f'the two test boards did not both connect: {e}')

    @classmethod
    def tearDownClass(cls):
        code = cls.app.quit()
        log = cls.app.log()
        cls.app.cleanup()
        assert code == 0 and '[exit] boards released' in log, log

    def test_both_are_listed_and_one_with_keys_is_shown(self):
        # Commands are carried out a moment after they are accepted: wait for automatic and a fresh layer read.
        state = self.app.until(lambda: (s := self.app.state())['follow'] == 'auto' and s['valid'] and s['status'].count('Connected') and s,
                               what='automatic, with a board on show')
        self.assertEqual({b['serial'] for b in state['boards']}, {SERIAL, SECOND})
        self.assertEqual({d['serial'] for d in state['devices']}, {SERIAL, SECOND})
        shown = next(b for b in state['boards'] if b['id'] == state['selectedDevice'])
        if any(b['keys'] for b in state['boards']): self.assertTrue(shown['keys'], 'a board with keys comes before a keyless one')
        self.assertEqual(state['follow'], 'auto')
        self.assertTrue(state['valid'])
        # With several boards the status names the one on show.
        self.assertTrue(state['status'].startswith(shown['name'] + ' · Connected'), state['status'])

    def test_each_board_can_be_chosen_and_automatic_comes_back(self):
        app = self.app
        boards = {b['serial']: b for b in app.state()['boards']}
        for serial in (SECOND, SERIAL):
            board = boards[serial]
            self.assertEqual(app.post('/api/host/command', dict(op='connect', id=board['id']))[0], 202)
            state = app.until(lambda: (s := app.state())['selectedDevice'] == board['id'] and s['board'] and s, timeout=10, what=f'{serial} shown')
            self.assertEqual(state['follow'], board['id'])
            self.assertEqual(json.loads((app.data / 'preferences.json').read_text())['pinned'], serial)
            self.assertEqual(state['boards'][0]['serial'] in boards, True)
            self.assertIsNone(state['pointingDevice'], 'a chosen board borrows no devices')
        app.menu('board:auto')
        app.until(lambda: app.state()['follow'] == 'auto', what='automatic')
        self.assertIsNone(json.loads((app.data / 'preferences.json').read_text())['pinned'])

    def test_a_chosen_board_shows_its_own_layout(self):
        app = self.app
        layouts = {}
        for board in app.state()['boards']:
            app.post('/api/host/command', dict(op='connect', id=board['id']))
            state = app.until(lambda: (s := app.state())['selectedDevice'] == board['id'] and s['board'] and s, timeout=10, what='shown')
            layouts[board['serial']] = (state['board']['uid'], state['board']['fingerprint'], state['board']['pointing'])
            self.assertEqual(state['board']['name'], board['name'])
            self.assertEqual({k: v for k, v in state['board']['pointing'].items() if v}, board['pointing'])
        app.post('/api/host/command', dict(op='connect', id='auto'))
        self.assertEqual(len(layouts), 2)
