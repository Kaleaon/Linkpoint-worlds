#!/usr/bin/env python3
"""Playwright end-to-end verification for web/invite/index.html and web/invite-client/.

Verifies:
1. Valid signed invites show the green 'Verified Invite' pill and launch linkpoint://join#.
2. Tampered, mismatched-pk, and expired invites show plain-language errors, hide
   'Verified Invite', and never inject a launch iframe.
3. Browsers without WebCrypto Ed25519 support fail closed with an explicit
   'Unverified in this browser' pill and no auto-launch.
4. Legacy unsigned invites never show 'Verified Invite'.
5. web/invite-client/ fails closed on verifyInviteSignature when WebCrypto throws,
   reveals manual copy fallback boxes on clipboard failures without success toasts,
   and emits distinct protocol v1 payloads for 1-on-1 vs Group (8+) modes.
"""

from __future__ import annotations

import argparse
import functools
import http.server
import json
import pathlib
import socketserver
import sys
import threading
from typing import Any

from playwright.sync_api import sync_playwright

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
WEB_ROOT_DIR = REPO_ROOT / "web"
VECTORS_PATH = WEB_ROOT_DIR / "shared" / "test-vectors.json"


class QuietTCPServer(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


class QuietStaticHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: Any) -> None:
        pass


def start_web_server() -> tuple[QuietTCPServer, str]:
    handler = functools.partial(QuietStaticHandler, directory=str(WEB_ROOT_DIR))
    server = QuietTCPServer(("127.0.0.1", 0), handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, f"http://127.0.0.1:{port}"


def run_browser_checks(screenshot_dir: pathlib.Path | None = None) -> None:
    fixture = json.loads(VECTORS_PATH.read_text(encoding="utf-8"))
    vectors = {v["name"]: v for v in fixture["vectors"]}

    server, base_url = start_web_server()
    try:
        with sync_playwright() as p:
            browser = p.chromium.launch(headless=True)
            try:
                # --- 1. web/invite/index.html with valid signed invite ---
                ctx = browser.new_context(viewport={"width": 1024, "height": 800})
                page = ctx.new_page()
                page.add_init_script(
                    """(() => {
                      window.__launchedIframes = [];
                      const origCreate = document.createElement.bind(document);
                      document.createElement = function(tag, opts) {
                        const el = origCreate(tag, opts);
                        if (String(tag).toLowerCase() === 'iframe') {
                          Object.defineProperty(el, 'src', {
                            set(val) {
                              window.__launchedIframes.push(val);
                            },
                            get() {
                              return window.__launchedIframes[window.__launchedIframes.length - 1] || '';
                            },
                          });
                        }
                        return el;
                      };
                    })();"""
                )
                valid_token = vectors["valid_sphere"]["token"]
                page.goto(f"{base_url}/invite/index.html#{valid_token}", wait_until="networkidle")
                page.wait_for_selector("#valid-content:not(.hidden)")
                page.wait_for_timeout(300)

                pills = page.locator("#world-pills .pill").all_text_contents()
                assert "Verified Invite" in pills, f"Expected Verified Invite pill, got {pills}"
                assert "Sphere Planetoid" in pills, f"Expected Sphere Planetoid pill, got {pills}"
                assert "72 m radius" in pills, f"Expected 72 m radius pill, got {pills}"
                href = page.locator("#open-client-btn").get_attribute("href")
                assert href == f"linkpoint://join#{valid_token}", f"Unexpected open-client-btn href: {href}"
                launched = page.evaluate("() => window.__launchedIframes")
                assert launched == [f"linkpoint://join#{valid_token}"], f"Expected auto-launch iframe, got {launched}"
                print("PASS [web/invite valid signed invite]")

                if screenshot_dir:
                    page.screenshot(path=str(screenshot_dir / "invite-valid.png"), full_page=True)
                ctx.close()

                # --- 2. web/invite/index.html with tampered, mismatched pk, and expired invites ---
                for bad_name in ("tampered_world_name", "mutated_signature", "mismatched_pk", "expired"):
                    ctx = browser.new_context(viewport={"width": 1024, "height": 800})
                    page = ctx.new_page()
                    page.add_init_script(
                        """(() => {
                          window.__launchedIframes = [];
                          const origCreate = document.createElement.bind(document);
                          document.createElement = function(tag, opts) {
                            const el = origCreate(tag, opts);
                            if (String(tag).toLowerCase() === 'iframe') {
                              Object.defineProperty(el, 'src', {
                                set(val) { window.__launchedIframes.push(val); },
                                get() { return ''; },
                              });
                            }
                            return el;
                          };
                        })();"""
                    )
                    bad_token = vectors[bad_name]["token"]
                    page.goto(f"{base_url}/invite/index.html#{bad_token}", wait_until="networkidle")
                    page.wait_for_selector("#error-box:not(.hidden)")
                    page.wait_for_timeout(300)

                    assert page.locator("#valid-content").evaluate("el => el.classList.contains('hidden')"), (
                        f"{bad_name}: valid-content must remain hidden"
                    )
                    pills = page.locator("#world-pills .pill").all_text_contents()
                    assert "Verified Invite" not in pills, f"{bad_name}: must not show Verified Invite"
                    launched = page.evaluate("() => window.__launchedIframes")
                    assert launched == [], f"{bad_name}: must not inject launch iframe, got {launched}"
                    err_text = page.locator("#error-box").text_content() or ""
                    assert len(err_text.strip()) > 10, f"{bad_name}: expected plain-language error"
                    for jargon in ("EndpointTicket", "ALPN", "TopicId"):
                        assert jargon not in err_text, f"{bad_name}: jargon leaked in error: {err_text}"
                    print(f"PASS [web/invite rejected {bad_name}]: {err_text}")

                    if screenshot_dir and bad_name in ("tampered_world_name", "expired"):
                        page.screenshot(path=str(screenshot_dir / f"invite-{bad_name}.png"), full_page=True)
                    ctx.close()

                # --- 3. web/invite/index.html when WebCrypto Ed25519 is unavailable ---
                ctx = browser.new_context(viewport={"width": 1024, "height": 800})
                page = ctx.new_page()
                page.add_init_script(
                    """(() => {
                      window.__launchedIframes = [];
                      const origCreate = document.createElement.bind(document);
                      document.createElement = function(tag, opts) {
                        const el = origCreate(tag, opts);
                        if (String(tag).toLowerCase() === 'iframe') {
                          Object.defineProperty(el, 'src', {
                            set(val) { window.__launchedIframes.push(val); },
                            get() { return ''; },
                          });
                        }
                        return el;
                      };
                      const origImport = crypto.subtle.importKey.bind(crypto.subtle);
                      crypto.subtle.importKey = async function(fmt, keyData, alg, ...rest) {
                        if (alg === 'Ed25519' || (alg && alg.name === 'Ed25519')) {
                          const err = new Error('Ed25519 is not supported');
                          err.name = 'NotSupportedError';
                          throw err;
                        }
                        return origImport(fmt, keyData, alg, ...rest);
                      };
                    })();"""
                )
                page.goto(f"{base_url}/invite/index.html#{valid_token}", wait_until="networkidle")
                page.wait_for_selector("#valid-content:not(.hidden)")
                page.wait_for_timeout(300)

                pills = page.locator("#world-pills .pill").all_text_contents()
                assert "Verified Invite" not in pills, f"Must not show Verified Invite without Ed25519: {pills}"
                assert "Unverified in this browser" in pills, f"Expected Unverified in this browser pill: {pills}"
                notice = page.locator("#verification-notice").text_content() or ""
                assert "desktop app" in notice.lower(), f"Expected desktop app explanation, got: {notice}"
                launched = page.evaluate("() => window.__launchedIframes")
                assert launched == [], f"Must not auto-launch when unverified, got {launched}"
                print("PASS [web/invite unverified_browser fail-closed]")

                if screenshot_dir:
                    page.screenshot(path=str(screenshot_dir / "invite-unverified-browser.png"), full_page=True)
                ctx.close()

                # --- 4. web/invite/index.html with legacy unsigned invite ---
                ctx = browser.new_context(viewport={"width": 1024, "height": 800})
                page = ctx.new_page()
                legacy_token = vectors["legacy_unsigned"]["token"]
                page.goto(f"{base_url}/invite/index.html#{legacy_token}", wait_until="networkidle")
                page.wait_for_selector("#valid-content:not(.hidden)")
                pills = page.locator("#world-pills .pill").all_text_contents()
                assert "Verified Invite" not in pills, f"Legacy invite must never show Verified Invite: {pills}"
                print(f"PASS [web/invite legacy unsigned]: {pills}")
                ctx.close()

                # --- 5. web/invite-client/index.html: mode switches, clipboard fallbacks, fail-closed crypto ---
                ctx = browser.new_context(viewport={"width": 1280, "height": 800})
                page = ctx.new_page()
                page.add_init_script(
                    """(() => {
                      Object.defineProperty(navigator, 'clipboard', {
                        configurable: true,
                        value: {
                          writeText: async () => { throw new Error('Clipboard blocked'); },
                        },
                      });
                    })();"""
                )
                page.goto(f"{base_url}/invite-client/index.html", wait_until="networkidle")
                page.wait_for_function(
                    "() => window.LinkpointCrypto && document.getElementById('profile-did-full').textContent.length > 10"
                )

                # Verify fail-closed verifyInviteSignature when WebCrypto throws
                sig_check = page.evaluate(
                    """async (token) => {
                      const bytes = window.LinkpointCrypto.fromBase64Url(token);
                      const payload = JSON.parse(new TextDecoder().decode(bytes));
                      return await window.LinkpointCrypto.verifyInviteSignature(payload, {
                        subtle: {
                          importKey: async () => {
                            const err = new Error('Ed25519 not supported');
                            err.name = 'NotSupportedError';
                            throw err;
                          },
                          verify: async () => true,
                        },
                      });
                    }""",
                    valid_token,
                )
                assert sig_check["verified"] is False and sig_check["status"] == "unverified_browser", (
                    f"Expected fail-closed unverified_browser, got {sig_check}"
                )
                print(f"PASS [invite-client fail-closed verifyInviteSignature]: {sig_check}")

                # Enter world in 1-on-1 mode and inspect invite payload
                page.click("#btn-enter-world")
                page.wait_for_selector("#world-screen:not(.hidden)")
                page.click("#btn-toggle-invite")
                page.wait_for_selector("#invite-friends-panel:not(.hidden)")

                direct_url = page.locator("#invite-https-preview").text_content() or ""
                direct_note = page.locator("#invite-mode-note").text_content() or ""
                direct_payload = page.evaluate(
                    """(url) => {
                      const token = url.split('#')[1];
                      return JSON.parse(new TextDecoder().decode(window.LinkpointCrypto.fromBase64Url(token)));
                    }""",
                    direct_url,
                )

                # Switch to Group (8+) mode and inspect invite payload
                page.click("#invite-switch-swarm")
                page.wait_for_function(
                    """(prev) => document.getElementById('invite-https-preview').textContent !== prev""",
                    arg=direct_url,
                )
                swarm_url = page.locator("#invite-https-preview").text_content() or ""
                swarm_note = page.locator("#invite-mode-note").text_content() or ""
                swarm_payload = page.evaluate(
                    """(url) => {
                      const token = url.split('#')[1];
                      return JSON.parse(new TextDecoder().decode(window.LinkpointCrypto.fromBase64Url(token)));
                    }""",
                    swarm_url,
                )

                assert direct_payload["m"] != swarm_payload["m"] or direct_payload["r"] != swarm_payload["r"], (
                    f"Expected distinct invite payloads between modes: direct={direct_payload}, swarm={swarm_payload}"
                )
                assert direct_note != swarm_note and len(swarm_note) > 20, (
                    f"Expected distinct mode notes: direct={direct_note!r}, swarm={swarm_note!r}"
                )
                print(
                    f"PASS [invite-client mode switch]: direct=({direct_payload['m']},{direct_payload['r']}m) "
                    f"vs swarm=({swarm_payload['m']},{swarm_payload['r']}m)"
                )

                # Test clipboard failure on btn-copy-invite-link -> manual fallback shown, NO toast
                page.click("#btn-copy-invite-link")
                page.wait_for_selector("#invite-copy-fallback:not(.hidden)")
                fallback_val = page.locator("#invite-copy-fallback-input").input_value()
                assert fallback_val == swarm_url, f"Expected fallback input to hold invite URL"
                assert page.locator("#toast").evaluate("el => el.classList.contains('hidden')"), (
                    "Toast must NOT be shown when invite link copy fails"
                )
                print("PASS [invite-client clipboard fallback for invite link]")

                if screenshot_dir:
                    page.screenshot(
                        path=str(screenshot_dir / "invite-client-mode-and-copy-fallback.png"),
                        full_page=True,
                    )

                # Test clipboard failure on btn-copy-phrase -> manual fallback shown, NO toast
                page.click("#btn-leave-world")
                page.wait_for_selector("#btn-open-backup-top:not(.hidden)")
                page.click("#btn-open-backup-top")
                page.wait_for_selector("#backup-modal[open]")
                page.click("#tab-backup-phrase")
                page.wait_for_selector("#recovery-phrase-grid .phrase-word")
                page.click("#btn-copy-phrase")
                page.wait_for_selector("#phrase-copy-fallback:not(.hidden)")
                phrase_fallback = page.locator("#phrase-copy-fallback-input").input_value()
                assert len(phrase_fallback.split()) == 12, f"Expected 12 words in fallback, got {phrase_fallback!r}"
                assert page.locator("#toast").evaluate("el => el.classList.contains('hidden')"), (
                    "Toast must NOT be shown when recovery phrase copy fails"
                )
                print("PASS [invite-client clipboard fallback for recovery phrase]")

                if screenshot_dir:
                    page.screenshot(
                        path=str(screenshot_dir / "invite-client-phrase-copy-fallback.png"),
                        full_page=False,
                    )
                ctx.close()
            finally:
                browser.close()
    finally:
        server.shutdown()


def main() -> int:
    parser = argparse.ArgumentParser(description="Run browser invite verifier checks.")
    parser.add_argument("--screenshots", type=pathlib.Path, default=None)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    run_browser_checks(args.screenshots)
    print("All Playwright invite verifier browser checks passed.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
