"""Run with uv run --with playwright python prototypes/test_layout_lab.py (Chromium installed)."""
from pathlib import Path
import unittest

from playwright.sync_api import sync_playwright


class LayoutLabTests(unittest.TestCase):
    def test_pause_button_toggles_after_reload_and_reset(self):
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch()
            for action in ("reload", "reset"):
                with self.subTest(action=action):
                    page = browser.new_page(viewport={"width": 1440, "height": 960})
                    page.goto(Path(__file__).with_name("layout-lab.html").resolve().as_uri())
                    pause = page.locator("#pause-button")
                    status = page.locator("#capture-status")
                    pause.click()
                    self.assertEqual(pause.inner_text(), "继续")
                    if action == "reload":
                        page.locator("#wrap-toggle").click()
                        page.reload()
                    else:
                        page.locator("#reset-config").click()

                    # Either state can be restored, but the first click must
                    # actually perform the action the button currently offers.
                    before = pause.inner_text()
                    self.assertIn(before, ("暂停", "继续"))
                    self.assertEqual("已冻结" in status.inner_text(), before == "继续")
                    pause.click()
                    self.assertEqual(pause.inner_text(), "继续" if before == "暂停" else "暂停")
                    self.assertEqual("已冻结" in status.inner_text(), before == "暂停")
                    page.close()
            browser.close()


if __name__ == "__main__":
    unittest.main()
