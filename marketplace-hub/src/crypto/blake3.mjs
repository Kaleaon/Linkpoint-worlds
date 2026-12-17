/**
 * Pure-JS specification-compliant BLAKE3 cryptographic hash function.
 * Used for content-addressed `iroh-blobs` digests across Linkpoint Worlds.
 *
 * Reference: https://github.com/BLAKE3-team/BLAKE3-specs/blob/master/blake3.pdf
 */

const OUT_LEN = 32;
const BLOCK_LEN = 64;
const CHUNK_LEN = 1024;

const CHUNK_START = 1 << 0;
const CHUNK_END = 1 << 1;
const PARENT = 1 << 2;
const ROOT = 1 << 3;

const IV = new Uint32Array([
  0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
  0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
]);

const MSG_PERMUTATION = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

function rotr32(x, n) {
  return (x >>> n) | (x << (32 - n));
}

function g(state, a, b, c, d, mx, my) {
  state[a] = (state[a] + state[b] + mx) >>> 0;
  state[d] = rotr32(state[d] ^ state[a], 16);
  state[c] = (state[c] + state[d]) >>> 0;
  state[b] = rotr32(state[b] ^ state[c], 12);
  state[a] = (state[a] + state[b] + my) >>> 0;
  state[d] = rotr32(state[d] ^ state[a], 8);
  state[c] = (state[c] + state[d]) >>> 0;
  state[b] = rotr32(state[b] ^ state[c], 7);
}

function round(state, m) {
  // Columns
  g(state, 0, 4, 8, 12, m[0], m[1]);
  g(state, 1, 5, 9, 13, m[2], m[3]);
  g(state, 2, 6, 10, 14, m[4], m[5]);
  g(state, 3, 7, 11, 15, m[6], m[7]);
  // Diagonals
  g(state, 0, 5, 10, 15, m[8], m[9]);
  g(state, 1, 6, 11, 12, m[10], m[11]);
  g(state, 2, 7, 8, 13, m[12], m[13]);
  g(state, 3, 4, 9, 14, m[14], m[15]);
}

function permute(m) {
  const permuted = new Uint32Array(16);
  for (let i = 0; i < 16; i++) {
    permuted[i] = m[MSG_PERMUTATION[i]];
  }
  return permuted;
}

function compress(chainingValue, blockWords, counter, blockLen, flags) {
  const counterLow = Number(counter & 0xffffffffn) >>> 0;
  const counterHigh = Number((counter >> 32n) & 0xffffffffn) >>> 0;

  const state = new Uint32Array([
    chainingValue[0], chainingValue[1], chainingValue[2], chainingValue[3],
    chainingValue[4], chainingValue[5], chainingValue[6], chainingValue[7],
    IV[0], IV[1], IV[2], IV[3],
    counterLow, counterHigh, blockLen >>> 0, flags >>> 0,
  ]);

  let block = new Uint32Array(blockWords);
  for (let r = 0; r < 7; r++) {
    round(state, block);
    if (r < 6) {
      block = permute(block);
    }
  }

  for (let i = 0; i < 8; i++) {
    state[i] ^= state[i + 8];
    state[i + 8] ^= chainingValue[i];
  }
  return state;
}

function first8Words(compressionOutput) {
  return compressionOutput.slice(0, 8);
}

function wordsFromLittleEndianBytes(bytes) {
  const words = new Uint32Array(16);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  for (let i = 0; i < 16; i++) {
    words[i] = view.getUint32(i * 4, true);
  }
  return words;
}

class Output {
  constructor(inputChainingValue, blockWords, counter, blockLen, flags) {
    this.inputChainingValue = inputChainingValue;
    this.blockWords = blockWords;
    this.counter = counter;
    this.blockLen = blockLen;
    this.flags = flags;
  }

  chainingValue() {
    return first8Words(
      compress(
        this.inputChainingValue,
        this.blockWords,
        this.counter,
        this.blockLen,
        this.flags,
      ),
    );
  }

  rootOutputBytes(outLen = OUT_LEN) {
    const out = new Uint8Array(outLen);
    let outputBlockCounter = 0n;
    let offset = 0;
    while (offset < outLen) {
      const words = compress(
        this.inputChainingValue,
        this.blockWords,
        outputBlockCounter,
        this.blockLen,
        this.flags | ROOT,
      );
      const blockBytes = new Uint8Array(64);
      const view = new DataView(blockBytes.buffer);
      for (let i = 0; i < 16; i++) {
        view.setUint32(i * 4, words[i], true);
      }
      const take = Math.min(64, outLen - offset);
      out.set(blockBytes.subarray(0, take), offset);
      offset += take;
      outputBlockCounter += 1n;
    }
    return out;
  }
}

class ChunkState {
  constructor(keyWords, chunkCounter, flags) {
    this.chainingValue = new Uint32Array(keyWords);
    this.chunkCounter = chunkCounter;
    this.block = new Uint8Array(BLOCK_LEN);
    this.blockLen = 0;
    this.blocksCompressed = 0;
    this.flags = flags;
  }

  len() {
    return BLOCK_LEN * this.blocksCompressed + this.blockLen;
  }

  startFlag() {
    return this.blocksCompressed === 0 ? CHUNK_START : 0;
  }

  update(input) {
    let offset = 0;
    while (offset < input.length) {
      if (this.blockLen === BLOCK_LEN) {
        const blockWords = wordsFromLittleEndianBytes(this.block);
        this.chainingValue = first8Words(
          compress(
            this.chainingValue,
            blockWords,
            this.chunkCounter,
            BLOCK_LEN,
            this.flags | this.startFlag(),
          ),
        );
        this.blocksCompressed += 1;
        this.block = new Uint8Array(BLOCK_LEN);
        this.blockLen = 0;
      }
      const want = BLOCK_LEN - this.blockLen;
      const take = Math.min(want, input.length - offset);
      this.block.set(input.subarray(offset, offset + take), this.blockLen);
      this.blockLen += take;
      offset += take;
    }
  }

  output() {
    const blockWords = wordsFromLittleEndianBytes(this.block);
    return new Output(
      this.chainingValue,
      blockWords,
      this.chunkCounter,
      this.blockLen,
      this.flags | this.startFlag() | CHUNK_END,
    );
  }
}

function parentOutput(leftChildCv, rightChildCv, keyWords, flags) {
  const blockWords = new Uint32Array(16);
  blockWords.set(leftChildCv, 0);
  blockWords.set(rightChildCv, 8);
  return new Output(keyWords, blockWords, 0n, BLOCK_LEN, PARENT | flags);
}

function parentCv(leftChildCv, rightChildCv, keyWords, flags) {
  return parentOutput(leftChildCv, rightChildCv, keyWords, flags).chainingValue();
}

export class Blake3Hasher {
  constructor() {
    this.keyWords = new Uint32Array(IV);
    this.flags = 0;
    this.chunkState = new ChunkState(this.keyWords, 0n, this.flags);
    this.cvStack = [];
  }

  addChunkChainingValue(newCv, totalChunks) {
    let cv = newCv;
    let tc = totalChunks;
    while ((tc & 1n) === 0n) {
      cv = parentCv(this.cvStack.pop(), cv, this.keyWords, this.flags);
      tc >>= 1n;
    }
    this.cvStack.push(cv);
  }

  update(data) {
    const input =
      typeof data === 'string'
        ? new TextEncoder().encode(data)
        : data instanceof Uint8Array
          ? data
          : new Uint8Array(data);

    let offset = 0;
    while (offset < input.length) {
      if (this.chunkState.len() === CHUNK_LEN) {
        const chunkCv = this.chunkState.output().chainingValue();
        const totalChunks = this.chunkState.chunkCounter + 1n;
        this.addChunkChainingValue(chunkCv, totalChunks);
        this.chunkState = new ChunkState(this.keyWords, totalChunks, this.flags);
      }
      const want = CHUNK_LEN - this.chunkState.len();
      const take = Math.min(want, input.length - offset);
      this.chunkState.update(input.subarray(offset, offset + take));
      offset += take;
    }
    return this;
  }

  digest(outLen = OUT_LEN) {
    let output = this.chunkState.output();
    let parentNodesRemaining = this.cvStack.length;
    while (parentNodesRemaining > 0) {
      parentNodesRemaining -= 1;
      output = parentOutput(
        this.cvStack[parentNodesRemaining],
        output.chainingValue(),
        this.keyWords,
        this.flags,
      );
    }
    return output.rootOutputBytes(outLen);
  }

  digestHex(outLen = OUT_LEN) {
    return Array.from(this.digest(outLen), (b) => b.toString(16).padStart(2, '0')).join('');
  }
}

export function blake3Hex(data, outLen = OUT_LEN) {
  return new Blake3Hasher().update(data).digestHex(outLen);
}

export function blake3Bytes(data, outLen = OUT_LEN) {
  return new Blake3Hasher().update(data).digest(outLen);
}
