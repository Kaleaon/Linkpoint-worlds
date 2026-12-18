import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const stylesPath = path.resolve(__dirname, '../src/public/styles.css');
const css = fs.readFileSync(stylesPath, 'utf8');

function relativeLuminance(hex) {
  const clean = hex.replace('#', '');
  const [r, g, b] = [0, 2, 4].map((offset) => {
    const channel = parseInt(clean.slice(offset, offset + 2), 16) / 255;
    return channel <= 0.03928
      ? channel / 12.92
      : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrastRatio(hexA, hexB) {
  const lumA = relativeLuminance(hexA);
  const lumB = relativeLuminance(hexB);
  const lighter = Math.max(lumA, lumB);
  const darker = Math.min(lumA, lumB);
  return (lighter + 0.05) / (darker + 0.05);
}

function readToken(name) {
  const match = css.match(new RegExp(`${name}\\s*:\\s*(#[0-9a-fA-F]{6})\\s*;`));
  assert.ok(match, `Expected CSS custom property ${name} to be defined in styles.css`);
  return match[1].toLowerCase();
}

test('styles.css defines semantic dark accent and focus tokens with WCAG 2.2 AA contrast', () => {
  const bg = readToken('--bg');
  const surface = readToken('--surface');
  const accent = readToken('--accent');
  const accentSurface = readToken('--accent-surface');
  const accentSurfaceHover = readToken('--accent-surface-hover');
  const accentOnSurface = readToken('--accent-on-surface');
  const accentBorder = readToken('--accent-border');
  const focusOuter = readToken('--focus-ring-outer');
  const focusInner = readToken('--focus-ring-inner');

  assert.equal(accent, '#a855f7', 'Decorative brand --accent token must remain intact');
  assert.equal(accentSurface, '#7e22ce');
  assert.equal(accentSurfaceHover, '#9333ea');
  assert.equal(accentOnSurface, '#ffffff');
  assert.equal(accentBorder, '#c084fc');
  assert.equal(focusOuter, '#f8fafc');
  assert.equal(focusInner, '#0b1120');

  assert.ok(contrastRatio(accentOnSurface, accentSurface) >= 4.5, 'Resting .btn.secondary text contrast must be >= 4.5:1');
  assert.ok(contrastRatio(accentOnSurface, accentSurfaceHover) >= 4.5, 'Hover .btn.secondary text contrast must be >= 4.5:1');
  assert.ok(contrastRatio(accentBorder, surface) >= 3.0, '.btn.secondary border contrast against card surface must be >= 3:1');
  assert.ok(contrastRatio(focusOuter, bg) >= 3.0, 'Outer focus ring contrast against page background must be >= 3:1');
  assert.ok(contrastRatio(focusOuter, surface) >= 3.0, 'Outer focus ring contrast against card surface must be >= 3:1');
});

test('styles.css applies semantic tokens to .btn.secondary and overrides hover brightness filter', () => {
  assert.match(
    css,
    /\.btn\.secondary\s*\{[^}]*background:\s*var\(--accent-surface\);[^}]*color:\s*var\(--accent-on-surface\);[^}]*border-color:\s*var\(--accent-border\);[^}]*\}/s,
  );
  assert.match(
    css,
    /\.btn\.secondary:hover\s*\{[^}]*background:\s*var\(--accent-surface-hover\);[^}]*filter:\s*none;[^}]*\}/s,
  );
  assert.match(
    css,
    /\.brand-logo\s*\{[^}]*linear-gradient\(135deg,\s*var\(--primary\),\s*var\(--accent\)\)/s,
  );
});

test('styles.css defines a unified two-color :focus-visible ring without suppressing native outlines', () => {
  assert.doesNotMatch(css, /outline\s*:\s*none\b/i, 'Must not suppress native outlines with outline: none');

  const focusRuleMatch = css.match(
    /([^{}]+:focus-visible[^{}]*)\{([^}]*)\}/s,
  );
  assert.ok(focusRuleMatch, 'Expected a unified :focus-visible rule');

  const [, selectorList, declarations] = focusRuleMatch;
  for (const requiredSelector of [
    '.btn:focus-visible',
    '.tab:focus-visible',
    'input:focus-visible',
    'select:focus-visible',
    'textarea:focus-visible',
    'summary:focus-visible',
    '[tabindex]:focus-visible',
  ]) {
    assert.ok(
      selectorList.includes(requiredSelector),
      `Expected ${requiredSelector} in :focus-visible selector list`,
    );
  }

  assert.match(declarations, /outline:\s*2px solid var\(--focus-ring-outer\);/);
  assert.match(declarations, /outline-offset:\s*2px;/);
  assert.match(declarations, /box-shadow:\s*0 0 0 2px var\(--focus-ring-inner\);/);
});
