"""End-to-end checks of what the Python Overlay gained in x4.6.10 and #195, off-screen and
without a board: the Reload button, overlay.log, a crashed renderer loading again, the page's
warnings in the log, and the watchdog's stacks for a blocked thread.

    python -m unittest tests/e2e/test_parity.py -v
"""
import time
import unittest

from harness import Overlay

KEYS_READY = "() => document.querySelectorAll('.trainer-key-legend').length >= 52"


class ParityTest(unittest.TestCase):

    @classmethod
    def setUpClass(cls):
        cls.app = Overlay('--show-pointing')
        cls.page = cls.app.page('hostOverlay')
        cls.page.wait_for(KEYS_READY, timeout=20)
        cls.log_file = cls.app.data / 'overlay.log'

    @classmethod
    def tearDownClass(cls):
        cls.app.quit()
        cls.app.cleanup()

    def overlay_log(self):
        for _ in range(5):
            try: return self.log_file.read_text(encoding='utf-8', errors='replace')
            except OSError: time.sleep(0.05)
        return ''

    def until_logged(self, text, timeout=10):
        return self.app.until(lambda: text in self.overlay_log() and self.overlay_log(), timeout=timeout, what=f'{text!r} in overlay.log')

    def stdin(self, line):
        self.app.process.stdin.write(f'{line}\n'.encode()); self.app.process.stdin.flush()

    def test_1_overlay_log_says_when_it_started_and_names_no_address(self):
        text = self.until_logged('Keybard Overlay started: ')
        self.assertNotIn('http', text)
        self.assertRegex(text.splitlines()[0], r'^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d Keybard Overlay started: ')

    def test_2_the_reload_button_sends_the_whole_layout(self):
        # After the page's load event, which sends it the whole state once.
        self.app.wait_log('[startup] overlay page loaded', timeout=20)
        time.sleep(1)
        controls = self.app.page('controls.html')
        buttons = controls.evaluate("() => [...document.querySelectorAll('button')].map(b => [b.id, b.title, b.getAttribute('aria-label')])")
        self.assertEqual(buttons[2], ['reload', 'Reload', 'Reload board layout'])
        self.assertEqual([b[0] for b in buttons], ['move', 'resize', 'reload', 'collapse', 'more', 'close'])
        self.page.evaluate("""() => { window.__boards = 0; window.addEventListener('keybard-host-state', e => { if (e.detail.board) window.__boards++; }); }""")
        time.sleep(0.5)
        before = self.page.evaluate('() => window.__boards')
        if 'Host was held up' not in self.overlay_log():
            self.assertEqual(before, 0, 'steady: the board goes out only when its layout changes')
        controls.click('#reload')
        self.page.wait_for('n => window.__boards > n', before, timeout=3)
        self.page.wait_for(KEYS_READY)

    def test_3_page_warnings_go_to_the_log_once(self):
        for _ in range(3): self.page.evaluate("() => console.warn('kbo e2e warning')")
        self.page.evaluate("() => console.log('kbo e2e info')")
        text = self.until_logged('overlay page warning: kbo e2e warning')
        self.assertEqual(text.count('kbo e2e warning'), 1, 'the same one within 10 s is logged once')
        self.assertNotIn('kbo e2e info', text)

    def test_4_a_crashed_renderer_loads_again(self):
        try: self.page.call('Page.crash')
        except Exception: pass  # the connection goes with the renderer
        self.until_logged('overlay renderer ended (RenderProcessExited')
        for view in self.app.views.values(): view.close()
        self.app.views = {}

        def drawn():
            try: return self.app.page('hostOverlay', timeout=2).evaluate(KEYS_READY)
            except Exception:
                self.app.views = {}
                return False
        self.app.until(drawn, timeout=20, what='the overlay drawn again')
        type(self).page = self.app.page('hostOverlay')
        self.assertIn('reloading the overlay', self.overlay_log())

    def test_5_a_blocked_window_thread_is_logged_with_every_threads_stack(self):
        self.stdin('stall-main 7')
        text = self.until_logged('its window thread (main) has been blocked for', timeout=15)
        self.assertIn('Thread "main"', text)
        self.assertIn('Thread "keybard-host"', text)
        self.assertIn('ntdll.dll!', text)
        text = self.until_logged('Keybard Overlay responds again, after', timeout=10)
        # The host thread waits on the window thread for some window calls, so it may be reported
        # too; the window thread is reported first.
        main = text.index('its window thread (main) has been blocked')
        if 'its host thread (keybard-host) has been blocked' in text:
            self.assertLess(main, text.index('its host thread (keybard-host) has been blocked'))

    def test_6_a_blocked_host_thread_too(self):
        self.stdin('stall-host 7')
        marker = 'its host thread (keybard-host) has been blocked for'
        seen = self.overlay_log().count(marker)
        text = self.app.until(lambda: self.overlay_log().count(marker) > seen and self.overlay_log(), timeout=15, what='host blocked')
        section = text[text.rindex(marker):]
        self.assertIn('Thread "keybard-host"', section)
        self.until_logged('blocked (host thread (keybard-host))', timeout=10)
        # The page paused meanwhile; the next state carries the whole layout again.
        self.until_logged('Host was held up')
        self.page.wait_for(KEYS_READY, timeout=5)


class HandOffWhileStuckTest(unittest.TestCase):
    def test_a_quit_asked_for_ends_the_app_even_with_its_host_thread_stuck(self):
        """A newer start asks this one to quit and waits 10 s for the lock. A host thread that
        never answers again must not keep the old copy running: it ends itself within 8 s."""
        app = Overlay(demo=False)
        try:
            app.process.stdin.write(b'stall-host 60\n'); app.process.stdin.flush()
            time.sleep(0.5)
            asked = time.monotonic()
            status = app.post('/api/host/quit', {})[0]
            self.assertEqual(status, 202)
            code = app.process.wait(15)
            took = time.monotonic() - asked
            self.assertEqual(code, 0)
            self.assertLess(took, 12, 'ended by the backstop, in time for the other start')
            text = (app.data / 'overlay.log').read_text(encoding='utf-8', errors='replace')
            self.assertIn("hadn't ended the app after 8 s: ending it now", text)
        finally:
            app.cleanup()


if __name__ == '__main__':
    unittest.main()
