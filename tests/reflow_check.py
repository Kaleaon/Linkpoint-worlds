#!/usr/bin/env python3
"""Playwright WCAG 2.2 SC 1.4.10 reflow regression check.

Verifies that both `web/invite-client/index.html` and `worlds-lobby/src/ui.html`
have zero horizontal overflow at a 320x800 viewport (400% zoom at 1280px) while
preserving multi-column desktop layouts at 1280x800.
"""

from __future__ import annotations

import argparse
import functools
import http.server
import json
import os
import pathlib
import socketserver
import sys
import threading
from typing import Any

from playwright.sync_api import Page, sync_playwright

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
INVITE_CLIENT_DIR = REPO_ROOT / "web" / "invite-client"
LOBBY_UI_HTML = REPO_ROOT / "worlds-lobby" / "src" / "ui.html"

MOCK_LOBBY_STATE: dict[str, Any] = {
    "identity_fingerprint": "ed25519:7f3a9c12b4d8e01f",
    "session": {
        "role": "host",
        "world": {
            "world_name": "Aurora Planetoid",
            "manifold": "sphere",
            "radius": 64,
            "world_seed": "9876543210123456789",
            "topic_fingerprint": "topic_8f2a1c4d9e0b",
            "locked": False,
        },
        "guests": ["Explorer"],
    },
    "invite": {
        "custom_uri": "linkpoint://join#v1.eyJ3b3JsZCI6IkF1cm9yYSIsInRpY2tldCI6ImxwdGlja2V0MV9hYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3ODkifQ",
        "https_url": "https://linkpoint.world/join#v1.eyJ3b3JsZCI6IkF1cm9yYSIsInRpY2tldCI6ImxwdGlja2V0MV9hYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3ODkifQ",
        "raw_ticket": "lpticket1_abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz0123456789",
    },
    "pending_deep_link": None,
    "history": [
        {
            "id": "world-1",
            "world_name": "Aurora Planetoid",
            "manifold": "sphere",
            "radius": 64,
            "world_seed": "9876543210123456789",
            "topic_fingerprint": "topic_8f2a1c4d9e0b",
            "invite_uri": "linkpoint://join#v1.example",
            "is_hosted_by_me": True,
            "bookmarked": True,
        }
    ],
}


class QuietTCPServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


class QuietStaticHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: Any) -> None:
        pass


class LobbyMockHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format: str, *args: Any) -> None:
        pass

    def do_GET(self) -> None:
        if self.path in ("/", "/index.html"):
            body = LOBBY_UI_HTML.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        elif self.path == "/api/state":
            body = json.dumps(MOCK_LOBBY_STATE).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.end_headers()


def start_server(handler_cls: type[http.server.BaseHTTPRequestHandler]) -> tuple[QuietTCPServer, str]:
    server = QuietTCPServer(("127.0.0.1", 0), handler_cls)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, f"http://127.0.0.1:{port}"


def measure_overflow(page: Page, viewport_width: int = 320) -> dict[str, Any]:
    return page.evaluate(
        """(vw) => {
          const docScrollWidth = document.documentElement.scrollWidth;
          const bodyScrollWidth = document.body.scrollWidth;
          const overflowing = [];
          for (const el of document.querySelectorAll('*')) {
            const style = window.getComputedStyle(el);
            if (style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') {
              continue;
            }
            const rect = el.getBoundingClientRect();
            if (rect.width === 0 && rect.height === 0) {
              continue;
            }
            if (rect.right > vw + 0.5) {
              overflowing.push({
                tag: el.tagName.toLowerCase(),
                id: el.id || '',
                cls: typeof el.className === 'string' ? el.className : '',
                right: Math.round(rect.right * 10) / 10,
                width: Math.round(rect.width * 10) / 10,
              });
            }
          }
          return { docScrollWidth, bodyScrollWidth, overflowing };
        }""",
        viewport_width,
    )


def assert_no_overflow(page: Page, label: str, viewport_width: int = 320) -> None:
    metrics = measure_overflow(page, viewport_width)
    doc_w = metrics["docScrollWidth"]
    overflowing = metrics["overflowing"]
    if doc_w > viewport_width or overflowing:
        sample = overflowing[:10]
        raise AssertionError(
            f"[{label}] Horizontal overflow at {viewport_width}px: "
            f"scrollWidth={doc_w}, overflowing_count={len(overflowing)}, "
            f"sample={json.dumps(sample)}"
        )
    print(f"PASS [{label}]: scrollWidth={doc_w}px, overflowing=0")


def run_checks(screenshot_dir: pathlib.Path | None = None) -> None:
    invite_handler = functools.partial(QuietStaticHandler, directory=str(INVITE_CLIENT_DIR))
    invite_server, invite_url = start_server(invite_handler)
    lobby_server, lobby_url = start_server(LobbyMockHandler)

    try:
        with sync_playwright() as p:
            browser = p.chromium.launch(headless=True)
            try:
                # 1. Invite client at 320x800
                ctx = browser.new_context(viewport={"width": 320, "height": 800})
                page = ctx.new_page()
                page.goto(f"{invite_url}/index.html", wait_until="networkidle")
                page.wait_for_function(
                    "() => document.getElementById('profile-did-full').textContent.length > 10"
                )

                assert_no_overflow(page, "invite-client start screen (320x800)")

                # Verify #profile-did-full wraps across multiple lines and does not overlap #profile-verified-badge
                did_check = page.evaluate(
                    """() => {
                      const did = document.getElementById('profile-did-full');
                      const badge = document.getElementById('profile-verified-badge');
                      const didRect = did.getBoundingClientRect();
                      const badgeRect = badge.getBoundingClientRect();
                      const cardRect = did.closest('.card').getBoundingClientRect();
                      const lineHeight = parseFloat(getComputedStyle(did).lineHeight) || 20;
                      const overlaps = !(
                        didRect.right <= badgeRect.left + 0.5 ||
                        badgeRect.right <= didRect.left + 0.5 ||
                        didRect.bottom <= badgeRect.top + 0.5 ||
                        badgeRect.bottom <= didRect.top + 0.5
                      );
                      return {
                        didHeight: didRect.height,
                        lineHeight,
                        didRight: didRect.right,
                        cardRight: cardRect.right,
                        overlaps,
                      };
                    }"""
                )
                if did_check["didHeight"] <= did_check["lineHeight"] * 1.2:
                    raise AssertionError(
                        f"Expected #profile-did-full to wrap across multiple lines at 320px: {did_check}"
                    )
                if did_check["didRight"] > did_check["cardRight"] + 0.5:
                    raise AssertionError(
                        f"#profile-did-full extends past its card boundary: {did_check}"
                    )
                if did_check["overlaps"]:
                    raise AssertionError(
                        f"#profile-did-full overlaps #profile-verified-badge: {did_check}"
                    )
                print(f"PASS [invite-client DID wrap]: {did_check}")

                if screenshot_dir:
                    page.screenshot(
                        path=str(screenshot_dir / "invite-client-start-320.png"),
                        full_page=True,
                    )

                # In-world screen + Invite Friends panel at 320x800
                page.click("#btn-enter-world")
                page.wait_for_selector("#world-screen:not(.hidden)")
                assert_no_overflow(page, "invite-client in-world screen (320x800)")

                page.click("#btn-toggle-invite")
                page.wait_for_selector("#invite-friends-panel:not(.hidden)")
                assert_no_overflow(page, "invite-client in-world + invite panel (320x800)")

                if screenshot_dir:
                    page.screenshot(
                        path=str(screenshot_dir / "invite-client-inworld-320.png"),
                        full_page=True,
                    )

                # Leave world -> Backup phrase modal at 320x800
                page.click("#btn-leave-world")
                page.wait_for_selector("#btn-open-backup-top:not(.hidden)")
                page.click("#btn-open-backup-top")
                page.wait_for_selector("#backup-modal:not(.hidden)")
                page.click("#tab-backup-phrase")
                page.wait_for_selector("#recovery-phrase-grid .phrase-word")
                assert_no_overflow(page, "invite-client backup phrase modal (320x800)")

                phrase_cols_320 = page.evaluate(
                    """() => {
                      const cols = getComputedStyle(
                        document.getElementById('recovery-phrase-grid')
                      ).gridTemplateColumns.trim().split(/\\s+/);
                      return cols.length;
                    }"""
                )
                if phrase_cols_320 != 2:
                    raise AssertionError(
                        f"Expected 2 columns in .phrase-grid at 320px, got {phrase_cols_320}"
                    )
                print(f"PASS [invite-client phrase-grid 320px]: {phrase_cols_320} columns")

                if screenshot_dir:
                    page.screenshot(
                        path=str(screenshot_dir / "invite-client-backup-modal-320.png"),
                        full_page=False,
                    )
                ctx.close()

                # 2. Worlds Lobby active view at 320x800
                ctx = browser.new_context(viewport={"width": 320, "height": 800})
                page = ctx.new_page()
                page.goto(f"{lobby_url}/", wait_until="networkidle")
                page.wait_for_selector("#active-banner.visible")
                assert_no_overflow(page, "worlds-lobby active view (320x800)")

                if screenshot_dir:
                    page.screenshot(
                        path=str(screenshot_dir / "worlds-lobby-active-320.png"),
                        full_page=True,
                    )
                ctx.close()

                # 3. Desktop 1280x800 regression checks
                ctx = browser.new_context(viewport={"width": 1280, "height": 800})
                page = ctx.new_page()
                page.goto(f"{invite_url}/index.html", wait_until="networkidle")
                page.wait_for_function(
                    "() => document.getElementById('profile-did-full').textContent.length > 10"
                )
                invite_grid_desktop = page.evaluate(
                    """() => {
                      const cards = Array.from(document.querySelectorAll('#start-screen > .grid-2 > .card'));
                      return cards.map(c => {
                        const r = c.getBoundingClientRect();
                        return { top: Math.round(r.top), left: Math.round(r.left) };
                      });
                    }"""
                )
                if len(invite_grid_desktop) < 2 or invite_grid_desktop[0]["top"] != invite_grid_desktop[1]["top"] or invite_grid_desktop[0]["left"] == invite_grid_desktop[1]["left"]:
                    raise AssertionError(
                        f"Expected 2 side-by-side cards in invite-client at 1280x800: {invite_grid_desktop}"
                    )
                print(f"PASS [invite-client desktop 1280x800 .grid-2]: {invite_grid_desktop}")

                # Open backup phrase modal at 1280x800 -> expect 3 columns
                page.click("#btn-enter-world")
                page.click("#btn-leave-world")
                page.wait_for_selector("#btn-open-backup-top:not(.hidden)")
                page.click("#btn-open-backup-top")
                page.click("#tab-backup-phrase")
                page.wait_for_selector("#recovery-phrase-grid .phrase-word")
                phrase_cols_1280 = page.evaluate(
                    """() => {
                      const cols = getComputedStyle(
                        document.getElementById('recovery-phrase-grid')
                      ).gridTemplateColumns.trim().split(/\\s+/);
                      return cols.length;
                    }"""
                )
                if phrase_cols_1280 != 3:
                    raise AssertionError(
                        f"Expected 3 columns in .phrase-grid at 1280px, got {phrase_cols_1280}"
                    )
                print(f"PASS [invite-client phrase-grid 1280px]: {phrase_cols_1280} columns")
                ctx.close()

                ctx = browser.new_context(viewport={"width": 1280, "height": 800})
                page = ctx.new_page()
                page.goto(f"{lobby_url}/", wait_until="networkidle")
                page.wait_for_selector("#active-banner.visible")
                lobby_grid_desktop = page.evaluate(
                    """() => {
                      const cards = Array.from(document.querySelectorAll('.grid-2 > .card'));
                      return cards.map(c => {
                        const r = c.getBoundingClientRect();
                        return { top: Math.round(r.top), left: Math.round(r.left) };
                      });
                    }"""
                )
                if len(lobby_grid_desktop) < 2 or lobby_grid_desktop[0]["top"] != lobby_grid_desktop[1]["top"] or lobby_grid_desktop[0]["left"] == lobby_grid_desktop[1]["left"]:
                    raise AssertionError(
                        f"Expected 2 side-by-side cards in worlds-lobby at 1280x800: {lobby_grid_desktop}"
                    )
                print(f"PASS [worlds-lobby desktop 1280x800 .grid-2]: {lobby_grid_desktop}")
                ctx.close()
            finally:
                browser.close()
    finally:
        invite_server.shutdown()
        lobby_server.shutdown()


def main() -> int:
    parser = argparse.ArgumentParser(description="Run 320px reflow regression checks.")
    parser.add_argument(
        "--screenshots",
        type=pathlib.Path,
        default=None,
        help="Optional directory to write verification screenshots.",
    )
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    run_checks(args.screenshots)
    print("All Playwright reflow checks passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
