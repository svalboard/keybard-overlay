"""The real Keybard website talking to this app: choose a language there, the overlay follows.

    set KEYBARD_OVERLAY_TEST_SITE=https://next.keybard.svalboard.com
    python -m unittest tests/e2e/test_keybard_site.py -v

Skipped without the variable: it loads the public site (once) and needs Playwright
(`pip install playwright`, `playwright install chromium`).

A headless browser opens the site and connects it to the Overlay as a user would have. The
site always calls port 5178, which belongs to the user's own Overlay, so the test forwards
those calls, unchanged and with the site's Origin, to the app under test on its own port.
What is checked is the site's own code against this app's server and overlay page.
"""
import os
import unittest

from harness import Overlay

SITE = os.environ.get('KEYBARD_OVERLAY_TEST_SITE')
LEGENDS = "() => document.body.innerText.split(String.fromCharCode(10))"


@unittest.skipUnless(SITE, 'set KEYBARD_OVERLAY_TEST_SITE to a Keybard site to run')
class KeybardSiteTest(unittest.TestCase):
    def test_a_language_chosen_on_the_site_changes_the_overlay(self):
        from playwright.sync_api import sync_playwright
        app = Overlay()
        try:
            overlay = app.page('hostOverlay')
            overlay.wait_for("() => document.querySelectorAll('.trainer-key-legend').length >= 52", timeout=20)
            calls = []

            def forward(route):
                request = route.request
                calls.append(f'{request.method} {request.url.split("5178", 1)[1].split("?")[0]} from {request.headers.get("origin")}')
                route.fulfill(response=route.fetch(url=request.url.replace('127.0.0.1:5178', f'127.0.0.1:{app.port}')))

            with sync_playwright() as playwright:
                browser = playwright.chromium.launch()
                context = browser.new_context()
                context.route('http://127.0.0.1:5178/**', forward)
                # As after the user connected the site to the Overlay once (the site remembers it).
                prefix = 'keybard-next:' if 'next.' in SITE else ''
                context.add_init_script(f"for (const p of ['{prefix}', 'keybard:', '']) try {{ localStorage.setItem(p + 'keybard-host-remote', '1'); }} catch (e) {{}}")
                page = context.new_page()
                page.goto(SITE, wait_until='networkidle')
                page.get_by_text('QWERTY Example').click()
                # On connecting, the site reads the Overlay's state. A site with Key legends on Automatic
                # leaves the Overlay on Automatic; an older one sends the language it shows (US).
                page.wait_for_timeout(4000)
                self.assertTrue(any(c.startswith('GET /api/host/state') for c in calls), calls)
                self.assertIn(SITE, calls[0])
                self.assertIn(app.state()['config']['layoutId'], ('auto', 'us'))
                self.assertIn('Z', overlay.evaluate(LEGENDS))
                choose = """(select, language) => {
                    const option = [...select.options].find(o => o.text === language);
                    Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value').set.call(select, option.value);
                    select.dispatchEvent(new Event('change', {bubbles: true}));
                }"""
                language = page.locator('select[aria-label="Keyboard layout"]')
                language.evaluate(choose, 'German')
                page.wait_for_timeout(2500)
                self.assertEqual(app.state()['config']['layoutId'], 'german')
                german = overlay.evaluate(LEGENDS)
                self.assertIn('Y', german)
                self.assertNotIn('Z', german)
                language.evaluate(choose, 'English (US)')
                page.wait_for_timeout(2500)
                self.assertEqual(app.state()['config']['layoutId'], 'us')
                self.assertIn('Z', overlay.evaluate(LEGENDS))
                browser.close()
        finally:
            app.quit(); app.cleanup()


if __name__ == '__main__':
    unittest.main(verbosity=2)
