"""Optional Playwright checks with isolated contexts and intercepted local requests only."""

import html
import os
import re
import shutil
import tempfile
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

import build
from test_site import DEB, TAG, TAR, fixture


def exercise(browser, site, prefix, width):
    base = "http://localhost" + prefix
    context = browser.new_context(viewport={"width": width, "height": 860},
                                  color_scheme="dark", locale="en-US")
    page = context.new_page()
    page.set_default_timeout(4000)
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))

    def serve(route):
        url = route.request.url
        path = site / (url.removeprefix(base) or "index.html")
        if not url.startswith(base) or path.parent != site or not path.is_file():
            errors.append(url)
            route.abort()
        else:
            route.fulfill(path=path)

    page.route("**/*", serve)
    page.add_init_script("""Object.defineProperty(navigator, 'clipboard', {
        value: { writeText: async value => window.copied = value }
    })""")
    expected = [html.unescape(code) for code in re.findall(
        r"<code>(.*?)</code>", (site / "index.html").read_text())]
    assert len(expected) == 2

    def check_copy(label):
        for filename, suffix in ((DEB, ".deb"), (TAR, ".tar.gz")):
            text = ("下载 " if label == "已复制" else "Download ") + suffix
            link = page.get_by_role("link", name=text, exact=True)
            expect(link).to_have_attribute("href", f"{build.RELEASES}/download/{TAG}/{filename}")
            expect(link).to_be_visible()

        for article, command in zip(page.locator(".package").all(), expected, strict=True):
            article.locator("button").click()
            expect(article.get_by_role("status")).to_have_text(label)
            assert page.evaluate("window.copied") == command

    page.goto(base)
    root = page.locator("html")
    expect(root).to_have_attribute("data-theme", "dark")
    expect(root).to_have_attribute("lang", "en")
    page.emulate_media(color_scheme="light")
    expect(root).to_have_attribute("data-theme", "light")
    page.locator("#theme").click()
    page.locator("#language").click()
    page.reload()
    expect(root).to_have_attribute("data-theme", "dark")
    expect(root).to_have_attribute("lang", "zh-CN")
    expect(page.locator("h1")).to_have_text("Sqarvo")
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    check_copy("已复制")
    if width < 730:
        menu = page.locator("#menu")
        menu.press("Enter")
        expect(menu).to_have_attribute("aria-expanded", "true")
        page.keyboard.press("Escape")
        expect(menu).to_be_focused()
        menu.click()
    page.locator('nav a[href="#features"]').click()
    expect(page).to_have_url(base + "#features")
    for shot in page.locator(".shot").all():
        assert shot.locator("img").evaluate("img => img.complete && img.naturalWidth > 0")
        shot.press("Enter")
        dialog = page.get_by_role("dialog")
        expect(dialog).to_be_visible()
        view = dialog.locator("#viewport")
        assert view.evaluate("v => v.scrollWidth <= v.clientWidth && v.scrollHeight <= v.clientHeight")
        dialog.locator("#zoom").click()
        assert view.evaluate("v => { v.scrollLeft = v.scrollWidth; return v.scrollLeft > 0 }")
        dialog.locator("#reset").click()
        assert view.evaluate("v => v.scrollLeft === 0")
        page.keyboard.press("Escape")
        expect(shot).to_be_focused()
        shot.click()
        dialog.locator("#close").click()
        expect(dialog).to_have_count(0)
    page.locator("#language").click()
    page.locator("#theme").click()
    expect(root).to_have_attribute("data-theme", "light")
    expect(root).to_have_attribute("lang", "en")
    assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
    page.locator(".hero .primary").click()
    expect(page).to_have_url(base + "#download")
    check_copy("Copied")
    page.evaluate("() => { navigator.clipboard.writeText = async () => { throw Error('denied') } }")
    for article, command in zip(page.locator(".package").all(), expected, strict=True):
        article.get_by_role("button", name="Copy command").click()
        expect(article.get_by_role("status")).to_have_text("Copy the selected command manually.")
        assert page.evaluate("getSelection().toString()") == command
    assert not errors, errors
    context.close()
    print("PASS", prefix, width)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir=build.HERE) as tmp, sync_playwright() as pw:
        site = Path(tmp) / "site"
        build.build(site, fixture(DEB, DEB + ".sha256", TAR, TAR + ".sha256"))
        chrome = os.getenv("CHROME_BIN") or shutil.which("google-chrome")
        browser = pw.chromium.launch(executable_path=chrome, headless=True)
        for path in ("/", "/Sqarvo/"):
            for size in (320, 390, 768, 1440):
                exercise(browser, site, path, size)
        browser.close()
