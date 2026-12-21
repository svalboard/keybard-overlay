"""End-to-end tests of the built app, off-screen and without a board.

    python -m unittest discover -s tests/e2e -v

Each test starts the real program with its windows parked off-screen, its own port and its
own data folder, and looks inside its web views through the DevTools protocol. No window is
shown, the mouse is not moved, and nothing takes the focus.
"""
import json
import os
import shutil
import tempfile
import time
import unittest
from pathlib import Path

from harness import (ROOT, remove_folder, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_EX_TRANSPARENT, Overlay, user32)

SHOTS = os.environ.get('KEYBARD_OVERLAY_SHOTS')  # a folder for pictures of the web views, when set
LOCAL = dict(Origin=None)
KEYS_READY = "() => document.querySelectorAll('.trainer-key-legend').length"
TEXT = "() => document.body.innerText"

CONTROLS_FIT = """() => {
    const out = [];
    for (const b of document.querySelectorAll('button')) {
        const r = b.getBoundingClientRect(), i = b.querySelector('svg').getBoundingClientRect();
        if (r.left < -0.5 || r.top < -0.5 || r.right > innerWidth + 0.5 || r.bottom > innerHeight + 0.5) out.push(b.id + ' leaves the window');
        if (r.height < innerHeight - 1) out.push(b.id + ' does not fill the height');
        if (i.left < r.left || i.top < r.top || i.right > r.right || i.bottom > r.bottom) out.push(b.id + ' icon leaves its button');
        if (Math.abs((i.top + i.bottom) / 2 - (r.top + r.bottom) / 2) > 1) out.push(b.id + ' icon is not centered');
        if (i.height < r.height * 0.5) out.push(b.id + ' icon is too small');
    }
    return out;
}"""


def shot(page, name):
    if SHOTS:
        Path(SHOTS).mkdir(parents=True, exist_ok=True)
        page.screenshot(Path(SHOTS) / name)


class DemoTest(unittest.TestCase):
    """One run of the app with the illustration board, checked from every side."""

    @classmethod
    def setUpClass(cls):
        cls.app = Overlay('--show-pointing')
        cls.page = cls.app.page('hostOverlay')
        cls.page.wait_for("() => document.querySelectorAll('.trainer-key-legend').length >= 52", timeout=20)

    @classmethod
    def tearDownClass(cls):
        cls.code = cls.app.quit()
        log = cls.app.log()
        lock = cls.app.data / 'host.lock'
        try:
            assert cls.code == 0, f'exit code {cls.code}\n{log}'
            assert '[exit] boards released' in log, log
            assert not lock.exists(), 'the lock file was left behind'
        finally:
            cls.app.cleanup()

    def test_01_bootstrap_names_the_build_and_gives_the_session_token(self):
        boot = self.app.bootstrap
        self.assertEqual(boot['apiVersion'], 1)
        self.assertIs(boot['paranoid'], False)
        self.assertGreaterEqual(len(boot['token']), 40)
        self.assertEqual(set(boot), {'token', 'apiVersion', 'paranoid', 'version', 'keybardCommit', 'testBuild'})
        self.assertRegex(boot['version'], r'^(dev|[vx]\d+(\.\d+){0,2})$')
        if not os.environ.get('KEYBARD_OVERLAY_EXE'):
            # The build under test was made from what is staged now.
            build = json.loads((ROOT / 'dist' / 'build.json').read_text())
            self.assertEqual({k: boot[k] for k in build}, build)

    def test_02_windows_are_off_screen_on_top_and_never_take_the_focus(self):
        windows = self.app.windows()
        overlay, controls = windows['Keybard · Overlay'], windows['Keybard · Overlay controls']
        for window in (overlay, controls):
            self.assertLess(window['rect'][0], -10000)
            self.assertLess(window['rect'][1], -10000)
            self.assertTrue(window['visible'])
            self.assertTrue(window['exstyle'] & WS_EX_TOPMOST)
            self.assertTrue(window['exstyle'] & WS_EX_NOACTIVATE)
            self.assertTrue(window['exstyle'] & 0x80, 'a tool window: not in Alt+Tab')
        # Every click on the overlay reaches the window underneath; the controls take clicks.
        self.assertTrue(overlay['exstyle'] & WS_EX_TRANSPARENT)
        self.assertTrue(overlay['exstyle'] & WS_EX_LAYERED)
        self.assertFalse(controls['exstyle'] & WS_EX_TRANSPARENT)
        # Six 24 px buttons, 4 px apart: 164 x 24 at any display scale.
        self.assertAlmostEqual(controls['rect'][2] / controls['rect'][3], 164 / 24, delta=0.05)
        self.assertLess(controls['rect'][2], overlay['rect'][2] / 5)
        mine = {w['hwnd'] for w in windows.values()}
        self.assertNotIn(user32.GetForegroundWindow(), mine, 'the Overlay took the focus')

    def test_03_the_overlay_page_draws_the_board_on_a_clear_background(self):
        facts = self.page.evaluate("""() => ({host: document.documentElement.dataset.keybardHost, native: window.__keybardNativeState,
            background: getComputedStyle(document.body).backgroundColor, keys: document.querySelectorAll('.trainer-key-legend').length,
            canvases: document.querySelectorAll('canvas').length, text: document.body.innerText})""")
        self.assertEqual(facts['host'], 'true')
        self.assertIs(facts['native'], True)
        self.assertEqual(facts['background'], 'rgba(0, 0, 0, 0)')
        self.assertEqual(facts['keys'], 52, 'the illustration board: eight clusters of five keys and two thumb clusters of six')
        self.assertGreater(facts['canvases'], 0, 'pointing devices are drawn')
        for legend in ('Tab', 'Space', 'Backspace', 'Q', 'W'):
            self.assertIn(legend, facts['text'].split('\n'))
        shot(self.page, 'overlay-demo.png')

    def test_04_the_overlay_page_cannot_reach_the_app_except_through_the_server(self):
        answer = self.page.evaluate("""async () => {
            if (!window.__TAURI_INTERNALS__) return 'no ipc';
            const tries = {};
            for (const [name, args] of [['controls', {action: 'collapse'}], ['colors_get', {}], ['colors_set', {appearance: {}}], ['plugin:autostart|enable', {}]]) {
                tries[name] = await window.__TAURI_INTERNALS__.invoke(name, args).then(() => 'allowed', e => 'denied: ' + e);
            }
            return tries;
        }""")
        if answer != 'no ipc':
            for name, result in answer.items():
                self.assertTrue(result.startswith('denied'), f'{name}: {result}')
        time.sleep(0.3)
        self.assertTrue(self.app.windows()['Keybard · Overlay']['visible'], 'the page collapsed the overlay')

    def test_05_the_overlay_page_can_navigate_nowhere_else(self):
        self.page.evaluate("() => { try { window.location.href = 'https://example.invalid/'; } catch (e) {} }")
        time.sleep(0.5)
        self.assertIn(f'127.0.0.1:{self.app.port}', self.page.url)

    def test_06_origin_host_and_token_rules(self):
        app, base = self.app, f'127.0.0.1:{self.app.port}'
        ok = app.get('/api/host/state', Origin='https://keybard.svalboard.com')
        self.assertEqual(ok[0], 200)
        self.assertEqual(ok[2]['Access-Control-Allow-Origin'], 'https://keybard.svalboard.com')
        self.assertEqual(app.get('/api/host/state', Origin='https://next.keybard.svalboard.com')[0], 200)
        for origin in ('https://svalboard.github.io', 'https://morganvenable.github.io', 'https://evil.example',
                       'http://keybard.svalboard.com', 'https://keybard.svalboard.com.evil.example', 'null'):
            status, _, headers = app.get('/api/host/state', Origin=origin)
            self.assertEqual(status, 403, origin)
            self.assertIsNone(headers.get('Access-Control-Allow-Origin'), origin)
        # DNS rebinding: the right address under another host name.
        self.assertEqual(app.get('/api/host/bootstrap', Host='evil.example')[0], 403)
        self.assertEqual(app.get('/api/host/bootstrap', Host=f'evil.example:{app.port}')[0], 403)
        # A website may use the API but never fetch the page itself.
        self.assertEqual(app.get('/', Origin='https://keybard.svalboard.com')[0], 403)
        # Writes need the session token, from an allowed origin.
        config = app.state()
        body = dict(config=config['config'], revision=config['revision'])
        self.assertEqual(app.post('/api/host/config', body, token=False)[0], 403)
        self.assertEqual(app.request('/api/host/config', body, {'X-Keybard-Token': 'x' * 43})[0], 403)
        self.assertEqual(app.post('/api/host/config', body, Origin='https://svalboard.github.io')[0], 403)
        # A website can never ask the app to quit, even with the token.
        self.assertEqual(app.post('/api/host/quit', {}, Origin='https://keybard.svalboard.com')[0], 403)
        self.assertIsNone(app.process.poll())
        # No page may frame the app's pages.
        headers = app.get('/')[2]
        self.assertEqual(headers['X-Frame-Options'], 'DENY')
        self.assertEqual(headers['Content-Security-Policy'], "frame-ancestors 'none'")
        self.assertEqual(app.get('/../Cargo.toml')[0], 404)
        self.assertEqual(app.get('/assets/..%2f..%2fbuild.json')[0], 404)
        self.assertEqual(app.get('/build.json')[0], 404, 'only the web build is served')
        self.assertEqual(app.get('/ui/controls.html')[0], 404, "the app's own pages are not on the server")
        # The preflight a browser sends from the hosted site.
        status, _, headers = app.request('/api/host/config', method='OPTIONS', headers={'Origin': 'https://keybard.svalboard.com'})
        self.assertEqual(status, 204)
        self.assertEqual(headers['Access-Control-Allow-Private-Network'], 'true')

    def test_07_a_setting_from_keybard_reaches_the_overlay_at_once(self):
        app = self.app
        # The page is told natively, without polling: catch the event it gets.
        self.page.evaluate("""() => { window.__states = []; window.addEventListener('keybard-host-state', e => window.__states.push(e.detail.config.capitalAlphas)); }""")
        state = app.state()
        capitals = not state['config']['capitalAlphas']
        status, reply, _ = app.post('/api/host/config', dict(config=dict(state['config'], capitalAlphas=capitals), revision=state['revision']),
                                    Origin='https://keybard.svalboard.com')
        self.assertEqual((status, reply), (200, {'revision': state['revision'] + 1}))
        self.page.wait_for("want => window.__states.includes(want)", capitals, timeout=2)
        # A stale revision is refused, and an unknown field too.
        self.assertEqual(app.post('/api/host/config', dict(config=state['config'], revision=state['revision']))[0], 409)
        self.assertEqual(app.post('/api/host/config', dict(config=dict(state['config'], bogus=1), revision=state['revision'] + 1))[0], 400)
        saved = json.loads((app.data / 'preferences.json').read_text())
        self.assertEqual(saved['config']['capitalAlphas'], capitals)

    def test_08_the_controls_collapse_and_expand_the_overlay(self):
        controls = self.app.page('controls.html')
        buttons = controls.evaluate("() => [...document.querySelectorAll('button')].map(b => [b.id, b.title])")
        self.assertEqual(buttons, [['move', 'Drag overlay'], ['resize', 'Drag to resize overlay'], ['reload', 'Reload'], ['collapse', 'Collapse overlay'],
                                   ['more', 'Overlay controls'], ['close', 'Close overlay']])
        controls.click('#collapse')
        self.app.until(lambda: not self.app.windows()['Keybard · Overlay']['visible'], what='overlay hidden')
        self.assertTrue(self.app.windows()['Keybard · Overlay controls']['visible'])
        controls.wait_for("() => document.documentElement.dataset.collapsed === 'true'")
        self.assertEqual(controls.evaluate("() => [document.getElementById('collapse').title, document.getElementById('resize').disabled]"),
                         ['Expand overlay', True])
        controls.click('#collapse')
        self.app.until(lambda: self.app.windows()['Keybard · Overlay']['visible'], what='overlay shown')
        controls.wait_for("() => document.documentElement.dataset.collapsed === 'false'")

    def test_08b_the_controls_fit_their_window_at_every_display_and_text_scale(self):
        """Windows sizes the window by the display's scale (100 to 200%). The web view draws the
        page at that scale times the Text size setting (100 to 225%), so the page has fewer CSS
        pixels than the window was made for. The buttons must fill the window whatever both are."""
        controls = self.app.page('controls.html')
        # As it really is on this computer, whatever its settings.
        self.assertEqual(controls.evaluate(CONTROLS_FIT), [])
        try:
            for display in (1, 1.25, 1.5, 2):
                for text in (1, 1.25, 1.5, 2.25):
                    width, height = round(164 * display), round(24 * display)  # the window, in device pixels
                    scale = display * text
                    controls.viewport(max(1, int(width / scale)), max(1, int(height / scale)), scale)
                    self.assertEqual(controls.evaluate(CONTROLS_FIT), [], f'display {display:.0%}, text {text:.0%}')
            # His own screen: a 150% display with Text size at 125%.
            controls.viewport(int(246 / 1.875), int(36 / 1.875), 1.875)
            self.assertEqual(controls.evaluate(CONTROLS_FIT), [])
            self.assertEqual(controls.evaluate("() => document.querySelectorAll('button').length"), 6)
            controls.viewport(164, 24)
            sizes = controls.evaluate("() => [...document.querySelectorAll('button')].map(b => { const r = b.getBoundingClientRect(); return [Math.round(r.width), Math.round(r.height)]; })")
            self.assertEqual(sizes, [[24, 24]] * 6, 'at the plain size: six 24 px buttons, 4 px apart')
            shot(controls, 'controls.png')
        finally:
            controls.real_viewport()

    def test_09_the_grips_move_and_resize_the_overlay(self):
        """Driven with synthetic pointer events inside the controls page: the real pointer never
        moves. (On a screen the app follows the real pointer; a test run takes the page's word.)"""
        app, controls = self.app, self.app.page('controls.html')
        ratio = controls.evaluate('() => devicePixelRatio')
        rect = lambda title: app.windows()[title]['rect']
        before, before_controls = rect('Keybard · Overlay'), rect('Keybard · Overlay controls')
        x, y = controls.center('#move')
        controls.mouse('mouseMoved', x, y); controls.mouse('mousePressed', x, y, 1)
        controls.mouse('mouseMoved', x - 40, y - 60, 1); controls.mouse('mouseReleased', x - 40, y - 60)
        moved = app.until(lambda: rect('Keybard · Overlay') != before and rect('Keybard · Overlay'), what='overlay moved')
        time.sleep(0.3)
        moved, moved_controls = rect('Keybard · Overlay'), rect('Keybard · Overlay controls')
        self.assertAlmostEqual(moved[0] - before[0], -40 * ratio, delta=3)
        self.assertAlmostEqual(moved[1] - before[1], -60 * ratio, delta=3)
        self.assertEqual(moved[2:], before[2:], 'moving never resizes')
        # The controls stay above the overlay's top-right corner.
        self.assertAlmostEqual(moved_controls[0] - before_controls[0], moved[0] - before[0], delta=2)
        self.assertAlmostEqual(moved_controls[1] - before_controls[1], moved[1] - before[1], delta=2)
        # The resize grip: right is larger. The bottom edge stays put, and the size is saved on release.
        x, y = controls.center('#resize')
        controls.mouse('mouseMoved', x, y); controls.mouse('mousePressed', x, y, 1)
        controls.mouse('mouseMoved', x + 40, y, 1)  # still inside the window: a synthetic pointer has no capture
        app.until(lambda: rect('Keybard · Overlay')[2] > moved[2], what='overlay grew while dragging')
        self.assertEqual(app.state()['config']['scale'], 100, 'not saved until the grip is let go')
        controls.mouse('mouseReleased', x + 40, y)
        scale = app.until(lambda: app.state()['config']['scale'] != 100 and app.state()['config']['scale'], what='scale saved')
        self.assertTrue(100 < scale <= 150, scale)
        grown = rect('Keybard · Overlay')
        self.assertAlmostEqual(grown[2] / moved[2], scale / 100, delta=0.02)
        self.assertAlmostEqual(grown[1] + grown[3], moved[1] + moved[3], delta=2)
        self.assertEqual(json.loads((app.data / 'preferences.json').read_text())['config']['scale'], scale)
        # Back to where it started, for the tests that follow.
        state = app.state()
        app.post('/api/host/config', dict(config=dict(state['config'], scale=100), revision=state['revision']))
        app.menu('place')
        app.until(lambda: rect('Keybard · Overlay') == before, what='overlay back in place')

    def test_09b_the_menu_button_asks_for_the_menu(self):
        self.app.page('controls.html').click('#more')
        self.app.wait_log('entries (not shown: test run)')

    def test_10_menu_choices_change_the_overlay(self):
        app = self.app
        both = app.windows()['Keybard · Overlay']['rect']
        app.menu('hands:Left')
        app.until(lambda: app.state()['config']['hands'] == 'Left', what='hands')
        app.until(lambda: app.windows()['Keybard · Overlay']['rect'][3] != both[3], what='overlay resized for one hand')
        self.page.wait_for("() => document.querySelectorAll('.trainer-key-legend').length === 26")
        app.menu('hands:Both')
        app.until(lambda: app.windows()['Keybard · Overlay']['rect'][2:] == both[2:], what='overlay size restored')
        app.menu('style:High contrast')
        app.until(lambda: app.state()['config']['appearance']['fill'] == '#000000', what='style')
        app.menu('pointing:pills')
        app.until(lambda: app.state()['config']['pointingPills'] is False, what='pills off')
        app.menu('pointing:pills')
        app.menu('place')
        app.menu('nonsense')
        self.assertIsNone(app.process.poll())

    def test_11_the_colors_panel_changes_the_look_live_and_follows_other_changes(self):
        app = self.app
        app.menu('colors')
        colors = app.page('colors.html')
        colors.wait_for("() => document.documentElement.dataset.ready === 'true'")
        window = app.until(lambda: app.windows().get('Overlay colors'), what='colors window')
        self.assertLess(window['rect'][0], -10000)
        labels = colors.evaluate("() => [...document.querySelectorAll('main > span')].map(s => s.textContent).filter(Boolean)")
        self.assertEqual(labels, ['Key fill', 'Outline', 'Legend', 'Layer change', 'Held keys', 'Outline width'])
        colors.click('button[data-width="3"]')
        app.until(lambda: app.state()['config']['appearance']['width'] == 3, what='width')
        colors.evaluate("() => { const s = document.getElementById('fillAlpha'); s.value = 4; s.dispatchEvent(new Event('input')); }")
        app.until(lambda: app.state()['config']['appearance']['fillAlpha'] == 40, what='opacity')
        self.assertEqual(colors.evaluate("() => document.getElementById('fillAlpha-readout').textContent"), '40%')
        colors.evaluate("() => { const s = document.getElementById('legend'); s.value = '#ff8800'; s.dispatchEvent(new Event('input')); }")
        app.until(lambda: app.state()['config']['appearance']['legend'] == '#ff8800', what='color')
        # A change made elsewhere (a menu) shows in the panel.
        app.menu('style:Dark')
        colors.wait_for("() => document.getElementById('legend').value === '#f0f5f7'")
        # The panel fits its real window, which is made larger for Windows' Text size setting.
        fit = colors.evaluate("() => [document.getElementById('panel').getBoundingClientRect().height, innerHeight, document.documentElement.scrollWidth, innerWidth]")
        self.assertLessEqual(fit[0], fit[1] + 0.5, fit)
        self.assertLessEqual(fit[2], fit[3] + 0.5, fit)
        # Everything fits the panel's window (330 x 304) without scrolling.
        colors.viewport(330, 304)
        shot(colors, 'colors.png')
        self.assertLessEqual(colors.evaluate("() => document.getElementById('panel').getBoundingClientRect().height"), 304)
        colors.evaluate("() => document.getElementById('reset').click()")
        defaults = app.until(lambda: app.state()['config']['appearance']['fillAlpha'] == 0 and app.state()['config']['appearance'], what='reset')
        self.assertEqual((defaults['outline'], defaults['halo'], defaults['width']), ('#dce5ec', True, 1))
        # Dark and light themes both keep text readable (WCAG AA, 4.5:1).
        for scheme in ('light', 'dark'):
            colors.color_scheme(scheme)
            ratio = colors.evaluate("""() => {
                const lum = c => { const [r, g, b] = c.match(/[\\d.]+/g).slice(0, 3).map(v => { v /= 255; return v <= .03928 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4; }); return .2126 * r + .7152 * g + .0722 * b; };
                const style = getComputedStyle(document.body), muted = getComputedStyle(document.querySelector('output'));
                const pair = (a, b) => (Math.max(lum(a), lum(b)) + .05) / (Math.min(lum(a), lum(b)) + .05);
                return Math.min(pair(style.color, style.backgroundColor), pair(muted.color, style.backgroundColor));
            }""")
            self.assertGreaterEqual(ratio, 4.5, scheme)

    def test_12_hiding_takes_the_controls_along_and_showing_brings_both_back(self):
        app = self.app
        self.assertEqual(app.post('/api/host/command', dict(op='show', value=False))[0], 202)
        app.until(lambda: not any(app.windows()[t]['visible'] for t in ('Keybard · Overlay', 'Keybard · Overlay controls')), what='hidden')
        self.assertIs(app.state()['visible'], False)
        app.menu('show')
        app.until(lambda: all(app.windows()[t]['visible'] for t in ('Keybard · Overlay', 'Keybard · Overlay controls')), what='shown')
        self.assertEqual(app.post('/api/host/command', dict(op='format-disk'))[0], 400)
        self.assertEqual(app.post('/api/host/command', dict(op='show', value=1))[0], 400)

    def test_12b_the_close_button_hides_the_overlay_until_it_is_shown_again(self):
        """The × at the end of the grips: the overlay and its controls go at once, with no question
        asked, and the app keeps running. Keybard, or the tray, brings it back."""
        app, titles = self.app, ('Keybard · Overlay', 'Keybard · Overlay controls')
        app.page('controls.html').click('#close')
        app.until(lambda: not any(app.windows()[t]['visible'] for t in titles), timeout=2, what='closed')
        self.assertIs(app.state()['visible'], False)
        self.assertIsNone(app.process.poll(), 'closing the overlay does not quit the app')
        # Turning the Overlay on in Keybard shows it again.
        self.assertEqual(app.post('/api/host/command', dict(op='show', value=True), Origin='https://keybard.svalboard.com')[0], 202)
        app.until(lambda: all(app.windows()[t]['visible'] for t in titles), what='shown from Keybard')
        # And so does the tray's Show overlay.
        app.page('controls.html').click('#close')
        app.until(lambda: not app.state()['visible'], what='closed again')
        app.menu('show')
        app.until(lambda: all(app.windows()[t]['visible'] for t in titles), what='shown from the tray')

    def test_12c_the_overlay_is_drawn_at_the_displays_scale_whatever_the_text_size(self):
        """Windows' Text size setting makes the web view draw pages larger. The overlay page is
        zoomed back, so legends and the sniper pill are the size the Python app draws them:
        at 100% size the page is 1050 CSS pixels wide, as in Qt."""
        app = self.app
        self.assertEqual(app.state()['config']['scale'], 100)
        width = self.page.evaluate('() => innerWidth')
        self.assertAlmostEqual(width, 1050, delta=2)

    def test_13_pointing_motion_reaches_the_page(self):
        # The demo rests for about 1.4 s of every 8; a still report goes once, not 60 times a second.
        for _ in range(8):
            seen = self.page.evaluate("""() => new Promise(resolve => {
                let count = 0, last = null;
                const on = e => { count++; last = e.detail; };
                window.addEventListener('keybard-host-pointing', on);
                setTimeout(() => { window.removeEventListener('keybard-host-pointing', on); resolve({count, last}); }, 1000);
            })""")
            if seen['count'] > 30: break
        self.assertGreater(seen['count'], 30, 'about 60 a second')
        self.assertIs(seen['last']['sniper'], True)
        self.assertEqual(set(seen['last']), {'sniper', 'boost', 'elapsedMs', 'left', 'right'})

    def test_14_the_computers_layout_is_in_the_state_for_automatic_legends(self):
        layout = self.app.state()['osLayout']
        self.assertIs(layout['available'], True)
        self.assertRegex(layout['id'], r'^[0-9A-F]{8}$')
        self.assertEqual(self.app.state()['config']['layoutId'], 'auto')

    def test_14b_a_language_chosen_in_keybard_changes_the_overlays_legends(self):
        """Keybard on the Unstable site sends its keyboard language, Shifted Key Symbols and AltGr
        Symbols with one write; the overlay redraws its legends at once."""
        app, site = self.app, 'https://next.keybard.svalboard.com'
        legends = lambda: self.page.evaluate(TEXT).split('\n')

        def send(**fields):
            state = app.state()
            status, reply, _ = app.post('/api/host/config', dict(config=dict(state['config'], **fields), revision=state['revision']), Origin=site)
            self.assertEqual(status, 200, reply)

        send(layoutId='us')
        self.page.wait_for("() => document.body.innerText.split('\\n').includes('Z')")
        self.assertNotIn('Y', legends(), 'the illustration board has a Z key and no Y key')
        # German swaps Y and Z, and the key that types ; in the US types ö.
        send(layoutId='german', shiftedLegends=True, altgrLegends=True)
        self.page.wait_for("() => document.body.innerText.split('\\n').includes('Y')", timeout=3)
        german = legends()
        self.assertNotIn('Z', german)
        self.assertTrue({'ö', 'Ö'} & set(german), german)
        self.assertEqual({k: app.state()['config'][k] for k in ('layoutId', 'shiftedLegends', 'altgrLegends')},
                         dict(layoutId='german', shiftedLegends=True, altgrLegends=True))
        send(layoutId='french')
        self.page.wait_for("() => !document.body.innerText.split('\\n').includes('Y')", timeout=3)
        self.assertNotEqual(legends(), german)
        # Automatic: the overlay follows the computer's own layout, which the app reads.
        send(layoutId='auto', altgrLegends=False)
        self.assertEqual(app.state()['config']['layoutId'], 'auto')
        send(layoutId='us')
        self.page.wait_for("() => document.body.innerText.split('\\n').includes('Z')", timeout=3)
        self.assertEqual(app.post('/api/host/config', dict(config=dict(app.state()['config'], layoutId='no such language!'), revision=app.state()['revision']), Origin=site)[0], 400)

    def test_14c_a_keybard_tab_can_wait_for_the_computers_layout_to_change(self):
        """The long poll behind Key legends: Automatic: answered at once for a page that doesn't know
        the layout, held for one that does, and closed to other origins."""
        import urllib.error
        import urllib.request
        app, site = self.app, 'https://keybard.svalboard.com'
        status, reply, headers = app.get('/api/host/layout?known=', Origin=site)
        self.assertEqual(status, 200)
        self.assertEqual(reply['osLayout'], app.state()['osLayout'])
        self.assertEqual(headers['Access-Control-Allow-Origin'], site)
        known = reply['osLayout']['id']
        request = urllib.request.Request(f"{app.url}/api/host/layout?known={known}", headers={'Origin': site})
        started = time.monotonic()
        with self.assertRaises((TimeoutError, urllib.error.URLError, OSError)):
            urllib.request.urlopen(request, timeout=1.5).read()
        self.assertGreater(time.monotonic() - started, 1.2, 'held while the layout stays the same')
        # The server still answers everything else while pages wait.
        self.assertEqual(app.get('/api/host/bootstrap')[0], 200)
        self.assertEqual(app.get('/api/host/layout?known=', Origin='https://svalboard.github.io')[0], 403)

    def test_14d_the_overlay_keeps_hearing_from_the_app_while_menus_are_used(self):
        """The overlay page blanks itself when it hears nothing for 1.2 s. Asking for the menus and
        choosing from them must never leave it that long without a state or a heartbeat."""
        app = self.app
        self.page.evaluate("""() => {
            window.__gaps = {last: performance.now(), worst: 0};
            const heard = () => { const now = performance.now(); window.__gaps.worst = Math.max(window.__gaps.worst, now - window.__gaps.last); window.__gaps.last = now; };
            window.addEventListener('keybard-host-state', heard); window.addEventListener('keybard-host-heartbeat', heard);
        }""")
        app.process.stdin.write(b'tray\n'); app.process.stdin.flush()
        app.wait_log('[tray-menu]')
        self.app.page('controls.html').click('#more')
        for entry in ('style:Dark', 'hands:Left', 'hands:Both', 'style:Outline only', 'held', 'held', 'pointing:show', 'pointing:show'):
            app.menu(entry)
            time.sleep(0.25)
        time.sleep(0.5)
        worst = self.page.evaluate("() => Math.max(window.__gaps.worst, performance.now() - window.__gaps.last)")
        self.assertLess(worst, 600, 'milliseconds without a word from the app')
        self.assertRegex(app.log(), r'\[tray-menu\] \d+ entries')

    def test_15_a_second_start_of_the_same_build_leaves_the_first_running(self):
        second = Overlay(port=self.app.port, data=self.app.data, wait=False)
        try:
            self.assertEqual(second.process.wait(20), 0)
            self.assertIn('[open] https://keybard.svalboard.com/#overlay', second.log())
        finally:
            second.close()
        self.assertIsNone(self.app.process.poll())
        self.assertEqual(self.app.get('/api/host/bootstrap')[1]['token'], self.app.token)


class ClosedTest(unittest.TestCase):
    def test_every_start_shows_the_overlay_whatever_an_earlier_run_saved(self):
        """As the Python app: a start always shows the overlay and its controls. An older build
        kept a close across starts in overlay-app.json, and a start weeks later showed the overlay
        for a moment and hid it again, which looked like a crash."""
        import tempfile
        data = Path(tempfile.mkdtemp(prefix='kbo-e2e-'))
        self.addCleanup(remove_folder, data)
        titles = ('Keybard · Overlay', 'Keybard · Overlay controls')
        # What the older build left behind, beside a setting of this app's that must survive.
        (data / 'overlay-app.json').write_text(json.dumps({'overlayClosed': True, 'updateChannel': 'unstable'}))
        app = Overlay(data=data)
        try:
            app.page('hostOverlay')
            app.until(lambda: all(app.windows().get(t, {}).get('visible') for t in titles), what='shown at start')
            # Still shown a moment later: nothing hides it once start-up is done.
            time.sleep(1.5)
            self.assertIs(app.state()['visible'], True)
            self.assertTrue(all(app.windows()[t]['visible'] for t in titles), 'hidden again after start')
            # The × hides it for this run.
            app.page('controls.html').click('#close')
            app.until(lambda: not app.state()['visible'], what='closed')
        finally:
            self.assertEqual(app.quit(), 0)
        self.assertEqual(json.loads((data / 'overlay-app.json').read_text()).get('updateChannel'), 'unstable')
        again = Overlay(data=data)
        try:
            again.until(lambda: all(again.windows().get(t, {}).get('visible') for t in titles), what='shown after a restart')
        finally:
            again.quit(); again.close()


class ParanoidTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.app = Overlay('--paranoid', demo=False)

    @classmethod
    def tearDownClass(cls):
        cls.app.quit(); cls.app.cleanup()

    def test_only_the_verified_page_is_served_and_no_website_is_trusted(self):
        app = self.app
        self.assertIs(app.bootstrap['paranoid'], True)
        status, page, headers = app.get('/')
        self.assertEqual(status, 200)
        self.assertIn('<html lang="en" data-keybard-host="true">', page[:400])
        self.assertIn("default-src 'none'", page[:2000])
        # The page served is the one whose checksum shipped with the app.
        import hashlib
        shipped = (ROOT / 'dist' / 'web-paranoid' / 'index.html').read_bytes()
        self.assertEqual((ROOT / 'dist' / 'web-paranoid' / 'SHA256SUMS.txt').read_text().split()[0], hashlib.sha256(shipped).hexdigest())
        self.assertEqual(page.encode('utf-8'), shipped.replace(b'<html lang="en">', b'<html lang="en" data-keybard-host="true">', 1))
        for path in ('/assets/index.js', '/favicon.png', '/build.json'):
            self.assertEqual(app.get(path)[0], 404, path)
        for origin in ('https://keybard.svalboard.com', 'https://next.keybard.svalboard.com'):
            self.assertEqual(app.get('/api/host/state', Origin=origin)[0], 403, origin)
        # A paranoid Overlay takes no quit request, even a local one with the token.
        self.assertEqual(app.post('/api/host/quit', {})[0], 403)
        self.assertIsNone(app.process.poll())
        self.assertNotIn('[update]', app.log())

    def test_a_normal_start_never_takes_over_from_a_paranoid_one(self):
        second = Overlay(port=self.app.port, data=self.app.data, wait=False, demo=False)
        try:
            self.assertEqual(second.process.wait(20), 0)
            self.assertIn('[open-paranoid]', second.log())
        finally:
            second.close()
        self.assertIsNone(self.app.process.poll())

    def test_a_paranoid_start_is_refused_while_a_normal_one_runs(self):
        normal = Overlay(demo=False)
        try:
            second = Overlay('--paranoid', port=normal.port, data=normal.data, wait=False, demo=False)
            try:
                self.assertEqual(second.process.wait(20), 0)
                self.assertIn('could not be confirmed to be in paranoid mode', second.log())
            finally:
                second.close()
            self.assertIsNone(normal.process.poll())
        finally:
            normal.quit(); normal.cleanup()


class HandOffTest(unittest.TestCase):
    """Another version already running: it is asked to quit, and the new start takes over."""

    def builds(self):
        """Two copies of the web build that say they are different releases."""
        folder = Path(tempfile.mkdtemp(prefix='kbo-e2e-builds-'))
        self.addCleanup(remove_folder, folder)
        out = []
        for tag in ('v4.6', 'v4.7'):
            shutil.copytree(ROOT / 'dist' / 'web', folder / tag / 'web')
            (folder / tag / 'build.json').write_text(json.dumps(dict(version=tag, keybardCommit='abc1234', testBuild=False)))
            out.append(folder / tag / 'web')
        return out

    def test_a_newer_version_takes_over_from_an_older_one(self):
        old_assets, new_assets = self.builds()
        old = Overlay('--assets', str(old_assets), demo=False)
        new = None
        try:
            self.assertEqual(old.bootstrap['version'], 'v4.6')
            new = Overlay('--assets', str(new_assets), port=old.port, data=old.data, demo=False, wait=False)
            self.assertEqual(old.process.wait(15), 0, 'the old one quit cleanly when asked')
            new.wait_ready()
            self.assertEqual(new.bootstrap['version'], 'v4.7')
            self.assertIn('[exit] boards released', old.log())
            self.assertNotEqual(new.bootstrap['token'], old.token)
        finally:
            if new is not None: new.quit(); new.close()
            old.cleanup()

    def test_an_overlay_that_will_not_answer_is_never_killed(self):
        import socket
        from harness import free_port
        data = Path(tempfile.mkdtemp(prefix='kbo-e2e-'))
        self.addCleanup(remove_folder, data)
        first = Overlay(data=data, demo=False)
        try:
            # A start aimed at a port where nothing answers can't ask the lock's owner to quit.
            second = Overlay(port=free_port(), data=data, wait=False, demo=False)
            try:
                self.assertEqual(second.process.wait(20), 3)
                self.assertIn('Another Keybard Overlay (an older build) is running. Quit it from its tray icon', second.log())
            finally:
                second.close()
            self.assertIsNone(first.process.poll())
        finally:
            first.quit(); first.cleanup()


if __name__ == '__main__':
    unittest.main(verbosity=2)
