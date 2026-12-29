/** Where the homepage's gradient runs: every event is a strand that comes in mixed and leaves in its agent's lane. */

/** The grid the strands are drawn on, in pixels. */
export const CELL = { width: 6, height: 12 };

export interface Artboard {
  width: number;
  height: number;
  strands: number;
  /** Where events come in. */
  source: { x: number; spread: number };
  /** One lane for each agent. It moves sideways between the heights `from` and `to`, each 0 to 1. */
  lanes: { x: number; spread: number; from: number; to: number }[];
  /** How far down a strand can start, 0 to 1. */
  rain: number;
}

/** For screens with room for text beside it. The lanes are the four columns of the board below. */
export const wide: Artboard = {
  width: 2560,
  height: 804,
  strands: 2200,
  source: { x: 1660, spread: 330 },
  lanes: [
    { x: 872, spread: 168, from: 0.46, to: 1 },
    { x: 1144, spread: 158, from: 0.35, to: 0.97 },
    { x: 1416, spread: 150, from: 0.16, to: 0.9 },
    { x: 1688, spread: 196, from: 0.06, to: 0.86 },
  ],
  rain: 0,
};

/** For phones, below the text. */
export const tall: Artboard = {
  width: 768,
  height: 324,
  strands: 900,
  source: { x: 400, spread: 215 },
  lanes: [-131, -44, 44, 131].map((x) => ({ x: 384 + x, spread: 44, from: 0.24, to: 0.86 })),
  rain: 0.42,
};

export interface Strand {
  lane: number;
  start: number;
  /** The horizontal position at a height from 0 to 1. */
  x: (height: number) => number;
}

/** A small seeded generator, so that a build and a browser draw the same strands. */
export function random(seed: number): () => number {
  let state = seed;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}

export function getStrands({ strands, source, lanes, rain }: Artboard, count = strands): Strand[] {
  const next = random(9);
  const spread = () => (next() + next() + next()) / 1.5 - 1;
  return Array.from({ length: count }, () => {
    const lane = Math.floor(next() * lanes.length);
    const { x, spread: width, from, to } = lanes[lane]!;
    const start = source.x + spread() * source.spread;
    const end = x + spread() * width;
    const late = next() * 0.05;
    return {
      lane,
      start: next() * rain,
      x(height) {
        const at = Math.min(1, Math.max(0, (height - from - late) / (to - from)));
        return start + (end - start) * at * at * at * (at * (at * 6 - 15) + 10);
      },
    };
  });
}
