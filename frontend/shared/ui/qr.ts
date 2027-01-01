/**
 * Pure TypeScript offline QR Code encoder (ISO/IEC 18004, Byte mode, ECC Level L, Versions 1–10).
 * Zero external dependencies and zero network/CDN requests — safe for sensitive `#pair=` URLs.
 */

const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);

(() => {
  let x = 1;
  for (let i = 0; i < 255; i += 1) {
    GF_EXP[i] = x;
    GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i += 1) {
    GF_EXP[i] = GF_EXP[i - 255];
  }
})();

function gfMul(a: number, b: number): number {
  if (a === 0 || b === 0) return 0;
  return GF_EXP[GF_LOG[a] + GF_LOG[b]];
}

function rsGeneratorPoly(degree: number): Uint8Array {
  let poly = new Uint8Array([1]);
  for (let i = 0; i < degree; i += 1) {
    const next = new Uint8Array(poly.length + 1);
    const root = GF_EXP[i];
    for (let j = 0; j < poly.length; j += 1) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], root);
    }
    poly = next;
  }
  return poly;
}

function rsEncode(data: Uint8Array, ecCount: number): Uint8Array {
  const gen = rsGeneratorPoly(ecCount);
  const res = new Uint8Array(ecCount);
  for (let i = 0; i < data.length; i += 1) {
    const factor = data[i] ^ res[0];
    res.copyWithin(0, 1);
    res[ecCount - 1] = 0;
    if (factor !== 0) {
      for (let j = 0; j < ecCount; j += 1) {
        res[j] ^= gfMul(gen[j + 1], factor);
      }
    }
  }
  return res;
}

interface VersionSpec {
  version: number;
  maxBytes: number;
  ecPerBlock: number;
  g1Blocks: number;
  g1Data: number;
  g2Blocks: number;
  g2Data: number;
  remainderBits: number;
  align: number[];
}

// ISO/IEC 18004 Level L tables for versions 1–10 (up to 271 UTF-8 bytes)
const VERSIONS: readonly VersionSpec[] = [
  { version: 1, maxBytes: 17, ecPerBlock: 7, g1Blocks: 1, g1Data: 19, g2Blocks: 0, g2Data: 0, remainderBits: 0, align: [] },
  { version: 2, maxBytes: 32, ecPerBlock: 10, g1Blocks: 1, g1Data: 34, g2Blocks: 0, g2Data: 0, remainderBits: 7, align: [6, 18] },
  { version: 3, maxBytes: 53, ecPerBlock: 15, g1Blocks: 1, g1Data: 55, g2Blocks: 0, g2Data: 0, remainderBits: 7, align: [6, 22] },
  { version: 4, maxBytes: 78, ecPerBlock: 20, g1Blocks: 1, g1Data: 80, g2Blocks: 0, g2Data: 0, remainderBits: 7, align: [6, 26] },
  { version: 5, maxBytes: 106, ecPerBlock: 26, g1Blocks: 1, g1Data: 108, g2Blocks: 0, g2Data: 0, remainderBits: 7, align: [6, 30] },
  { version: 6, maxBytes: 134, ecPerBlock: 18, g1Blocks: 2, g1Data: 68, g2Blocks: 0, g2Data: 0, remainderBits: 7, align: [6, 34] },
  { version: 7, maxBytes: 154, ecPerBlock: 20, g1Blocks: 2, g1Data: 78, g2Blocks: 0, g2Data: 0, remainderBits: 0, align: [6, 22, 38] },
  { version: 8, maxBytes: 192, ecPerBlock: 24, g1Blocks: 2, g1Data: 97, g2Blocks: 0, g2Data: 0, remainderBits: 0, align: [6, 24, 42] },
  { version: 9, maxBytes: 230, ecPerBlock: 30, g1Blocks: 2, g1Data: 116, g2Blocks: 0, g2Data: 0, remainderBits: 0, align: [6, 26, 46] },
  { version: 10, maxBytes: 271, ecPerBlock: 18, g1Blocks: 2, g1Data: 68, g2Blocks: 2, g2Data: 69, remainderBits: 0, align: [6, 28, 50] },
];

function bchRemainder(value: number, poly: number, degree: number): number {
  let rem = value << degree;
  const topBit = 1 << degree;
  while (rem >= topBit) {
    const shift = Math.floor(Math.log2(rem)) - degree;
    rem ^= poly << shift;
  }
  return rem;
}

function formatBits(mask: number): number {
  // Error correction level L = 0b01
  const data = (0b01 << 3) | (mask & 0x7);
  const rem = bchRemainder(data, 0x537, 10);
  return ((data << 10) | rem) ^ 0x5412;
}

function versionBits(version: number): number {
  const rem = bchRemainder(version, 0x1f25, 12);
  return (version << 12) | rem;
}

function buildCodewords(bytes: Uint8Array, spec: VersionSpec): number[] {
  const totalData = spec.g1Blocks * spec.g1Data + spec.g2Blocks * spec.g2Data;
  const bits: number[] = [];
  const pushBits = (val: number, len: number) => {
    for (let i = len - 1; i >= 0; i -= 1) {
      bits.push((val >>> i) & 1);
    }
  };

  // Byte mode indicator: 0100
  pushBits(0b0100, 4);
  pushBits(bytes.length, spec.version <= 9 ? 8 : 16);
  for (let i = 0; i < bytes.length; i += 1) {
    pushBits(bytes[i], 8);
  }
  const capacityBits = totalData * 8;
  const terminatorLen = Math.min(4, capacityBits - bits.length);
  pushBits(0, terminatorLen);
  while (bits.length % 8 !== 0) bits.push(0);

  const data: number[] = [];
  for (let i = 0; i < bits.length; i += 8) {
    let b = 0;
    for (let j = 0; j < 8; j += 1) b = (b << 1) | bits[i + j];
    data.push(b);
  }
  let padToggle = true;
  while (data.length < totalData) {
    data.push(padToggle ? 0xec : 0x11);
    padToggle = !padToggle;
  }

  const dataBlocks: Uint8Array[] = [];
  const ecBlocks: Uint8Array[] = [];
  let offset = 0;
  for (let i = 0; i < spec.g1Blocks; i += 1) {
    const block = Uint8Array.from(data.slice(offset, offset + spec.g1Data));
    offset += spec.g1Data;
    dataBlocks.push(block);
    ecBlocks.push(rsEncode(block, spec.ecPerBlock));
  }
  for (let i = 0; i < spec.g2Blocks; i += 1) {
    const block = Uint8Array.from(data.slice(offset, offset + spec.g2Data));
    offset += spec.g2Data;
    dataBlocks.push(block);
    ecBlocks.push(rsEncode(block, spec.ecPerBlock));
  }

  const interleaved: number[] = [];
  const maxDataLen = Math.max(spec.g1Data, spec.g2Data);
  for (let col = 0; col < maxDataLen; col += 1) {
    for (const block of dataBlocks) {
      if (col < block.length) interleaved.push(block[col]);
    }
  }
  for (let col = 0; col < spec.ecPerBlock; col += 1) {
    for (const ec of ecBlocks) {
      if (col < ec.length) interleaved.push(ec[col]);
    }
  }
  return interleaved;
}

function makeMatrix(size: number) {
  const modules: boolean[][] = Array.from({ length: size }, () =>
    Array<boolean>(size).fill(false),
  );
  const reserved: boolean[][] = Array.from({ length: size }, () =>
    Array<boolean>(size).fill(false),
  );
  const setFunc = (r: number, c: number, dark: boolean) => {
    if (r < 0 || r >= size || c < 0 || c >= size) return;
    modules[r][c] = dark;
    reserved[r][c] = true;
  };
  return { modules, reserved, setFunc };
}

function drawFinder(
  setFunc: (r: number, c: number, dark: boolean) => void,
  top: number,
  left: number,
) {
  for (let dr = -1; dr <= 7; dr += 1) {
    for (let dc = -1; dc <= 7; dc += 1) {
      const inOuter = dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6;
      const onBorder = dr === 0 || dr === 6 || dc === 0 || dc === 6;
      const inCenter = dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4;
      setFunc(top + dr, left + dc, inOuter && (onBorder || inCenter));
    }
  }
}

function drawAlignment(
  setFunc: (r: number, c: number, dark: boolean) => void,
  centerR: number,
  centerC: number,
) {
  for (let dr = -2; dr <= 2; dr += 1) {
    for (let dc = -2; dc <= 2; dc += 1) {
      const dist = Math.max(Math.abs(dr), Math.abs(dc));
      setFunc(centerR + dr, centerC + dc, dist === 2 || dist === 0);
    }
  }
}

function maskBit(mask: number, r: number, c: number): boolean {
  switch (mask) {
    case 0: return (r + c) % 2 === 0;
    case 1: return r % 2 === 0;
    case 2: return c % 3 === 0;
    case 3: return (r + c) % 3 === 0;
    case 4: return (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0;
    case 5: return ((r * c) % 2) + ((r * c) % 3) === 0;
    case 6: return (((r * c) % 2) + ((r * c) % 3)) % 2 === 0;
    case 7: return (((r + c) % 2) + ((r * c) % 3)) % 2 === 0;
    default: return false;
  }
}

function applyFormat(
  setFunc: (r: number, c: number, dark: boolean) => void,
  size: number,
  mask: number,
) {
  const fmt = formatBits(mask);
  const bit = (i: number) => ((fmt >>> i) & 1) === 1;

  // Around top-left finder
  for (let i = 0; i <= 5; i += 1) setFunc(8, i, bit(14 - i));
  setFunc(8, 7, bit(8));
  setFunc(8, 8, bit(7));
  setFunc(7, 8, bit(6));
  for (let i = 0; i <= 5; i += 1) setFunc(5 - i, 8, bit(5 - i));

  // Around bottom-left and top-right finders
  for (let i = 0; i <= 6; i += 1) setFunc(size - 1 - i, 8, bit(14 - i));
  for (let i = 0; i <= 7; i += 1) setFunc(8, size - 8 + i, bit(7 - i));
}

function penaltyScore(modules: boolean[][]): number {
  const n = modules.length;
  let score = 0;

  // Rule 1: runs of 5+ same-colored modules
  for (let r = 0; r < n; r += 1) {
    let runLen = 1;
    for (let c = 1; c < n; c += 1) {
      if (modules[r][c] === modules[r][c - 1]) {
        runLen += 1;
      } else {
        if (runLen >= 5) score += 3 + (runLen - 5);
        runLen = 1;
      }
    }
    if (runLen >= 5) score += 3 + (runLen - 5);
  }
  for (let c = 0; c < n; c += 1) {
    let runLen = 1;
    for (let r = 1; r < n; r += 1) {
      if (modules[r][c] === modules[r - 1][c]) {
        runLen += 1;
      } else {
        if (runLen >= 5) score += 3 + (runLen - 5);
        runLen = 1;
      }
    }
    if (runLen >= 5) score += 3 + (runLen - 5);
  }

  // Rule 2: 2x2 blocks
  for (let r = 0; r < n - 1; r += 1) {
    for (let c = 0; c < n - 1; c += 1) {
      const v = modules[r][c];
      if (v === modules[r][c + 1] && v === modules[r + 1][c] && v === modules[r + 1][c + 1]) {
        score += 3;
      }
    }
  }

  // Rule 4: dark module balance
  let dark = 0;
  for (let r = 0; r < n; r += 1) {
    for (let c = 0; c < n; c += 1) {
      if (modules[r][c]) dark += 1;
    }
  }
  const percent = (dark * 100) / (n * n);
  score += Math.floor(Math.abs(percent - 50) / 5) * 10;

  return score;
}

export function encodeQrMatrix(text: string): boolean[][] {
  const bytes = new TextEncoder().encode(text);
  const spec = VERSIONS.find((v) => bytes.length <= v.maxBytes);
  if (!spec) {
    throw new Error(`QR payload too long (${bytes.length} bytes; max 271 bytes)`);
  }

  const size = 17 + 4 * spec.version;
  const codewords = buildCodewords(bytes, spec);
  const allBits: boolean[] = [];
  for (const cw of codewords) {
    for (let i = 7; i >= 0; i -= 1) {
      allBits.push(((cw >>> i) & 1) === 1);
    }
  }
  for (let i = 0; i < spec.remainderBits; i += 1) {
    allBits.push(false);
  }

  const base = makeMatrix(size);
  drawFinder(base.setFunc, 0, 0);
  drawFinder(base.setFunc, 0, size - 7);
  drawFinder(base.setFunc, size - 7, 0);

  // Timing patterns
  for (let i = 8; i < size - 8; i += 1) {
    const dark = i % 2 === 0;
    if (!base.reserved[6][i]) base.setFunc(6, i, dark);
    if (!base.reserved[i][6]) base.setFunc(i, 6, dark);
  }

  // Alignment patterns
  const alignCoords = spec.align;
  for (const r of alignCoords) {
    for (const c of alignCoords) {
      const overlapsFinder =
        (r === 6 && c === 6) ||
        (r === 6 && c === alignCoords[alignCoords.length - 1]) ||
        (r === alignCoords[alignCoords.length - 1] && c === 6);
      if (!overlapsFinder) drawAlignment(base.setFunc, r, c);
    }
  }

  // Reserve format info cells & dark module
  applyFormat(base.setFunc, size, 0);
  base.setFunc(4 * spec.version + 9, 8, true);

  // Version info for v >= 7
  if (spec.version >= 7) {
    const vBits = versionBits(spec.version);
    for (let i = 0; i < 18; i += 1) {
      const dark = ((vBits >>> i) & 1) === 1;
      const a = Math.floor(i / 3);
      const b = (i % 3) + size - 11;
      base.setFunc(a, b, dark);
      base.setFunc(b, a, dark);
    }
  }

  // Place data bits in zig-zag order
  let bitIdx = 0;
  let upward = true;
  for (let col = size - 1; col >= 1; col -= 2) {
    if (col === 6) col -= 1;
    for (let step = 0; step < size; step += 1) {
      const r = upward ? size - 1 - step : step;
      for (let dc = 0; dc < 2; dc += 1) {
        const c = col - dc;
        if (!base.reserved[r][c]) {
          base.modules[r][c] = bitIdx < allBits.length ? allBits[bitIdx] : false;
          bitIdx += 1;
        }
      }
    }
    upward = !upward;
  }

  // Try all 8 mask patterns and select the lowest penalty score
  let bestMask = 0;
  let bestPenalty = Number.POSITIVE_INFINITY;
  let bestModules: boolean[][] = base.modules;

  for (let mask = 0; mask < 8; mask += 1) {
    const candidate = base.modules.map((row) => row.slice());
    for (let r = 0; r < size; r += 1) {
      for (let c = 0; c < size; c += 1) {
        if (!base.reserved[r][c] && maskBit(mask, r, c)) {
          candidate[r][c] = !candidate[r][c];
        }
      }
    }
    const setCandidate = (r: number, c: number, dark: boolean) => {
      candidate[r][c] = dark;
    };
    applyFormat(setCandidate, size, mask);
    const score = penaltyScore(candidate);
    if (score < bestPenalty) {
      bestPenalty = score;
      bestMask = mask;
      bestModules = candidate;
    }
  }

  // Ensure format bits match bestMask
  void bestMask;
  return bestModules;
}

export function qrSvgPath(matrix: boolean[][], quietZone = 4): { viewBoxSize: number; path: string } {
  const n = matrix.length;
  const viewBoxSize = n + quietZone * 2;
  const parts: string[] = [];
  for (let r = 0; r < n; r += 1) {
    for (let c = 0; c < n; c += 1) {
      if (matrix[r][c]) {
        parts.push(`M${c + quietZone},${r + quietZone}h1v1h-1z`);
      }
    }
  }
  return { viewBoxSize, path: parts.join("") };
}
