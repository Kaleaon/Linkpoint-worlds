/**
 * Minimal zero-dependency QR Code SVG generator (ISO/IEC 18004 Byte mode,
 * Error Correction Level L, Versions 1..15) for Linkpoint Worlds invite links.
 */
(function (global) {
  const GF_EXP = new Uint8Array(512);
  const GF_LOG = new Uint8Array(256);
  let x = 1;
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = x;
    GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255];

  function gfMul(a, b) {
    if (a === 0 || b === 0) return 0;
    return GF_EXP[GF_LOG[a] + GF_LOG[b]];
  }

  function rsGeneratorPoly(ecLen) {
    let poly = [1];
    for (let i = 0; i < ecLen; i++) {
      const next = new Array(poly.length + 1).fill(0);
      for (let j = 0; j < poly.length; j++) {
        next[j] ^= poly[j];
        next[j + 1] ^= gfMul(poly[j], GF_EXP[i]);
      }
      poly = next;
    }
    return poly;
  }

  function rsCompute(data, ecLen) {
    const gen = rsGeneratorPoly(ecLen);
    const msg = new Uint8Array(data.length + ecLen);
    msg.set(data);
    for (let i = 0; i < data.length; i++) {
      const factor = msg[i];
      if (factor !== 0) {
        for (let j = 0; j < gen.length; j++) {
          msg[i + j] ^= gfMul(gen[j], factor);
        }
      }
    }
    return msg.slice(data.length);
  }

  // [version]: [totalCodewords, ecPerBlock, numBlocksGroup1, dataPerBlockGroup1, numBlocksGroup2, dataPerBlockGroup2]
  // Level L tables for versions 1..15 (supports up to 520 bytes)
  const VERSION_SPECS = [
    null,
    [26, 7, 1, 19, 0, 0],
    [44, 10, 1, 34, 0, 0],
    [70, 15, 1, 55, 0, 0],
    [100, 20, 1, 80, 0, 0],
    [134, 26, 1, 108, 0, 0],
    [172, 18, 2, 68, 0, 0],
    [196, 20, 2, 78, 0, 0],
    [242, 24, 2, 97, 0, 0],
    [292, 30, 2, 116, 0, 0],
    [346, 18, 2, 68, 2, 69],
    [404, 20, 4, 81, 0, 0],
    [466, 24, 2, 92, 2, 93],
    [532, 26, 4, 107, 0, 0],
    [581, 30, 3, 115, 1, 116],
    [655, 22, 5, 87, 1, 88],
  ];

  const ALIGNMENT_CENTERS = [
    [],
    [],
    [6, 18],
    [6, 22],
    [6, 26],
    [6, 30],
    [6, 34],
    [6, 22, 38],
    [6, 24, 42],
    [6, 26, 46],
    [6, 28, 50],
    [6, 30, 54],
    [6, 32, 58],
    [6, 34, 62],
    [6, 26, 46, 66],
    [6, 26, 48, 70],
  ];

  function pickVersion(byteLen) {
    for (let v = 1; v < VERSION_SPECS.length; v++) {
      const s = VERSION_SPECS[v];
      const dataCap = s[2] * s[3] + s[4] * s[5];
      const headerBits = 4 + (v < 10 ? 8 : 16);
      const maxBytes = Math.floor((dataCap * 8 - headerBits) / 8);
      if (byteLen <= maxBytes) return v;
    }
    throw new Error("QR payload too long");
  }

  function encodeData(bytes, version) {
    const spec = VERSION_SPECS[version];
    const dataCap = spec[2] * spec[3] + spec[4] * spec[5];
    const bits = [];
    const pushBits = (val, len) => {
      for (let i = len - 1; i >= 0; i--) bits.push((val >> i) & 1);
    };
    pushBits(0b0100, 4); // Byte mode
    pushBits(bytes.length, version < 10 ? 8 : 16);
    for (const b of bytes) pushBits(b, 8);
    const maxBits = dataCap * 8;
    const term = Math.min(4, maxBits - bits.length);
    pushBits(0, term);
    while (bits.length % 8 !== 0) bits.push(0);
    const data = [];
    for (let i = 0; i < bits.length; i += 8) {
      let val = 0;
      for (let j = 0; j < 8; j++) val = (val << 1) | bits[i + j];
      data.push(val);
    }
    const pads = [0xec, 0x11];
    let p = 0;
    while (data.length < dataCap) {
      data.push(pads[p % 2]);
      p++;
    }

    // Split into blocks and interleave
    const [, ecPerBlock, g1Count, g1Data, g2Count, g2Data] = spec;
    const dataBlocks = [];
    const ecBlocks = [];
    let offset = 0;
    for (let i = 0; i < g1Count; i++) {
      const blk = data.slice(offset, offset + g1Data);
      offset += g1Data;
      dataBlocks.push(blk);
      ecBlocks.push(rsCompute(blk, ecPerBlock));
    }
    for (let i = 0; i < g2Count; i++) {
      const blk = data.slice(offset, offset + g2Data);
      offset += g2Data;
      dataBlocks.push(blk);
      ecBlocks.push(rsCompute(blk, ecPerBlock));
    }

    const out = [];
    const maxDataLen = Math.max(g1Data, g2Data);
    for (let i = 0; i < maxDataLen; i++) {
      for (const blk of dataBlocks) {
        if (i < blk.length) out.push(blk[i]);
      }
    }
    for (let i = 0; i < ecPerBlock; i++) {
      for (const ec of ecBlocks) out.push(ec[i]);
    }
    return out;
  }

  function buildMatrix(text) {
    const bytes = new TextEncoder().encode(text);
    const version = pickVersion(bytes.length);
    const size = version * 4 + 17;
    const matrix = Array.from({ length: size }, () => new Int8Array(size));
    const isFunc = Array.from({ length: size }, () => new Uint8Array(size));

    const setMod = (r, c, dark, func = true) => {
      if (r < 0 || c < 0 || r >= size || c >= size) return;
      matrix[r][c] = dark ? 1 : 0;
      if (func) isFunc[r][c] = 1;
    };

    const drawFinder = (r0, c0) => {
      for (let dr = -1; dr <= 7; dr++) {
        for (let dc = -1; dc <= 7; dc++) {
          const r = r0 + dr;
          const c = c0 + dc;
          if (r < 0 || c < 0 || r >= size || c >= size) continue;
          const inOuter = dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6;
          const dark =
            inOuter &&
            (dr === 0 || dr === 6 || dc === 0 || dc === 6 || (dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4));
          setMod(r, c, dark, true);
        }
      }
    };

    drawFinder(0, 0);
    drawFinder(0, size - 7);
    drawFinder(size - 7, 0);

    // Timing patterns
    for (let i = 8; i < size - 8; i++) {
      setMod(6, i, i % 2 === 0, true);
      setMod(i, 6, i % 2 === 0, true);
    }

    // Alignment patterns
    const centers = ALIGNMENT_CENTERS[version];
    for (const r of centers) {
      for (const c of centers) {
        if (isFunc[r][c]) continue;
        for (let dr = -2; dr <= 2; dr++) {
          for (let dc = -2; dc <= 2; dc++) {
            const dark = Math.max(Math.abs(dr), Math.abs(dc)) !== 1;
            setMod(r + dr, c + dc, dark, true);
          }
        }
      }
    }

    // Reserve format info + dark module
    for (let i = 0; i < 9; i++) {
      if (i !== 6) {
        setMod(8, i, false, true);
        setMod(i, 8, false, true);
      }
    }
    for (let i = 0; i < 8; i++) {
      setMod(8, size - 1 - i, false, true);
      setMod(size - 1 - i, 8, false, true);
    }
    setMod(size - 8, 8, true, true);

    // Reserve version info if version >= 7
    if (version >= 7) {
      let rem = version;
      for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
      const vbits = (version << 12) | rem;
      for (let i = 0; i < 18; i++) {
        const dark = ((vbits >>> i) & 1) === 1;
        const a = size - 11 + (i % 3);
        const b = Math.floor(i / 3);
        setMod(a, b, dark, true);
        setMod(b, a, dark, true);
      }
    }

    // Place data bits (mask 0: (r + c) % 2 === 0)
    const codewords = encodeData(bytes, version);
    let bitIdx = 0;
    const totalBits = codewords.length * 8;
    for (let right = size - 1; right >= 1; right -= 2) {
      if (right === 6) right = 5;
      for (let vert = 0; vert < size; vert++) {
        for (let j = 0; j < 2; j++) {
          const c = right - j;
          const upward = ((right + 1) & 2) === 0;
          const r = upward ? size - 1 - vert : vert;
          if (!isFunc[r][c]) {
            let bit = 0;
            if (bitIdx < totalBits) {
              bit = (codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1;
              bitIdx++;
            }
            if ((r + c) % 2 === 0) bit ^= 1; // Mask 0
            matrix[r][c] = bit;
          }
        }
      }
    }

    // Format info for Level L (01) + Mask 0 (000) -> 0b01000
    const fmtData = 0b01000;
    let rem = fmtData;
    for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
    const fmtBits = ((fmtData << 10) | rem) ^ 0x5412;

    for (let i = 0; i <= 5; i++) setMod(8, i, ((fmtBits >>> (14 - i)) & 1) === 1, true);
    setMod(8, 7, ((fmtBits >>> 8) & 1) === 1, true);
    setMod(8, 8, ((fmtBits >>> 7) & 1) === 1, true);
    setMod(7, 8, ((fmtBits >>> 6) & 1) === 1, true);
    for (let i = 9; i < 15; i++) setMod(14 - i, 8, ((fmtBits >>> (14 - i)) & 1) === 1, true);
    for (let i = 0; i < 8; i++) setMod(8, size - 1 - i, ((fmtBits >>> i) & 1) === 1, true);
    for (let i = 8; i < 15; i++) setMod(size - 15 + i, 8, ((fmtBits >>> i) & 1) === 1, true);

    return matrix;
  }

  function renderQrSvg(text) {
    const matrix = buildMatrix(text);
    const size = matrix.length;
    const quiet = 3;
    const total = size + quiet * 2;
    let rects = "";
    for (let r = 0; r < size; r++) {
      for (let c = 0; c < size; c++) {
        if (matrix[r][c]) {
          rects += `<rect x="${c + quiet}" y="${r + quiet}" width="1" height="1"/>`;
        }
      }
    }
    return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${total} ${total}" shape-rendering="crispEdges" role="img" aria-label="World invite QR code"><rect width="${total}" height="${total}" fill="#ffffff"/><g fill="#0f172a">${rects}</g></svg>`;
  }

  global.LinkpointQR = { renderQrSvg };
})(window);
