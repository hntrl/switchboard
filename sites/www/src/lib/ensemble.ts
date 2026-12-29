/** The homepage's art: an ensemble of agents, seated in rows around Switchboard, and the lines between them. */

/** The size of a cell of the dither on the page, in pixels. */
export const CELL = 2;

/** Indexes into the palette. What isn't drawn on is clear, and paper hides the lines behind a dot. */
export const PALETTE = ["#000000", "#fff3e2", "#ff9a26", "#1c45e6"];
const [PAPER, ORANGE, BLUE] = [1, 2, 3];

interface Layout {
  /** Where the rows are, seen from Switchboard: 0 is to its right, and a quarter turn is below it. */
  facing: number;
  /** How far away the first row is, and how far each row is from the one before, in cells. */
  first: number;
  step: number;
  rows: number;
  /** Half the angle of the first row and of the last, in radians. */
  angle: [number, number];
  /** The distance between two agents in a row. */
  gap: number;
  /** The radius of an agent. Switchboard is half as large again. */
  radius: number;
}

export const layouts = {
  small: {
    facing: Math.PI / 2,
    first: 38,
    step: 22,
    rows: 5,
    angle: [1.05, 0.68],
    gap: 16,
    radius: 5,
  },
  medium: { facing: 0, first: 58, step: 27, rows: 6, angle: [1.02, 0.8], gap: 18, radius: 6 },
  large: { facing: 0, first: 68, step: 30, rows: 8, angle: [1.02, 0.63], gap: 19, radius: 6 },
} satisfies Record<string, Layout>;

export type Size = keyof typeof layouts;

export interface Dot {
  x: number;
  y: number;
  radius: number;
  /** How much of it is orange, 0 to 1. */
  shade: number;
}

export interface Ensemble {
  width: number;
  height: number;
  switchboard: Dot;
  agents: Dot[];
}

export function getEnsemble(size: Size): Ensemble {
  const { facing, first, step, rows, angle, gap, radius }: Layout = layouts[size];
  const switchboard = { x: 0, y: 0, radius: Math.round(radius * 1.6), shade: 0 };
  const agents: Dot[] = [];
  for (let row = 0; row < rows; row += 1) {
    const away = first + row * step;
    const half = angle[0] + ((angle[1] - angle[0]) * row) / (rows - 1);
    const last = Math.round((2 * half * away) / gap);
    for (let seat = 0; seat <= last; seat += 1) {
      const turn = half * ((2 * seat) / last - 1);
      // The light falls on the rows in the middle, and wanders a little.
      const light = (row - rows * 0.32 - Math.sin(turn * 1.6 + 0.5)) / (rows * 0.27);
      agents.push({
        x: Math.round(Math.cos(facing + turn) * away),
        y: Math.round(Math.sin(facing + turn) * away),
        radius,
        shade: 0.3 + 0.62 * Math.exp(-light * light),
      });
    }
  }
  const dots = [switchboard, ...agents];
  const left = Math.min(...dots.map((dot) => dot.x - dot.radius));
  const top = Math.min(...dots.map((dot) => dot.y - dot.radius));
  for (const dot of dots) {
    dot.x -= left;
    dot.y -= top;
  }
  return {
    width: Math.max(...dots.map((dot) => dot.x + dot.radius)),
    height: Math.max(...dots.map((dot) => dot.y + dot.radius)),
    switchboard,
    agents,
  };
}

/** How far a dot reaches to each side, for each of its rows of cells from the top. */
const reaches = (radius: number) =>
  Array.from({ length: radius * 2 }, (_, row) =>
    Math.round(Math.sqrt(radius * radius - (row + 0.5 - radius) ** 2)),
  );

/** The outline of a dot as an SVG path. It covers the same cells as the drawing. */
export function outline({ x, y, radius }: Dot): string {
  return reaches(radius)
    .map((reach, row) => `M${x - reach} ${y - radius + row}h${reach * 2}v1h${-reach * 2}z`)
    .join("");
}

/** Bayer's 8 by 8 matrix: how much shade a cell needs before it's filled, 0 to 1. */
function threshold(x: number, y: number): number {
  let order = 0;
  for (let bit = 0; bit < 3; bit += 1) {
    const [right, down] = [(x >> bit) & 1, (y >> bit) & 1];
    order = order * 4 + ((right ^ down) * 2 + down);
  }
  return (order + 0.5) / 64;
}

/** The dots as indexes into the palette, row by row. */
export function drawDots({ width, height, switchboard, agents }: Ensemble): Uint8Array {
  const pixels = new Uint8Array(width * height);
  for (const dot of [switchboard, ...agents]) {
    reaches(dot.radius).forEach((reach, row) => {
      const y = dot.y - dot.radius + row;
      for (let x = dot.x - reach; x < dot.x + reach; x += 1) {
        const color = dot.shade > threshold(x, y) ? ORANGE : PAPER;
        pixels[y * width + x] = dot === switchboard ? BLUE : color;
      }
    });
  }
  return pixels;
}

const between = (from: Dot, to: Dot) => Math.hypot(to.x - from.x, to.y - from.y);

/** A curve between two dots as an SVG path. Of a few that could be, it's the one that meets the fewest others. */
export function connect(from: Dot, to: Dot, { agents }: Ensemble, random: () => number): string {
  const [x, y] = [(from.x + to.x) / 2, (from.y + to.y) / 2];
  let best = { met: Infinity, path: "" };
  for (let attempt = 0; attempt < 12; attempt += 1) {
    const bend = (random() - 0.5) * 0.5;
    const middle = { x: x - (to.y - from.y) * bend, y: y + (to.x - from.x) * bend };
    const met = agents.filter((agent) => {
      if (agent === from || agent === to) return false;
      return Array.from({ length: 24 }, (_, step) => (step + 1) / 25).some((at) => {
        const [a, b, c] = [(1 - at) ** 2, 2 * at * (1 - at), at * at];
        const [dx, dy] = [
          a * from.x + b * middle.x + c * to.x - agent.x,
          a * from.y + b * middle.y + c * to.y - agent.y,
        ];
        return Math.hypot(dx, dy) < agent.radius + 1;
      });
    }).length;
    const path = `M${from.x} ${from.y}Q${middle.x.toFixed(1)} ${middle.y.toFixed(1)} ${to.x} ${to.y}`;
    if (met < best.met) best = { met, path };
  }
  return best.path;
}

export function pick<T>(items: T[], random: () => number): T | undefined {
  return items[Math.floor(random() * items.length)];
}

/** An agent that `from` could reach: not one beside it, and not one across the room. */
export function pickAgent(
  { height, switchboard, agents }: Ensemble,
  from: Dot,
  busy: Dot[],
  random: () => number,
): Dot | undefined {
  const free = agents.filter((agent) => {
    if (agent === from || busy.includes(agent)) return false;
    const away = between(from, agent);
    return from === switchboard || (away > agent.radius * 6 && away < height * 0.45);
  });
  return pick(free, random);
}

/** The lines it opens with: Switchboard has started two agents, and one of them has reached a third. */
export function getOpening(ensemble: Ensemble, random: () => number): [Dot, Dot][] {
  const { switchboard } = ensemble;
  const busy: Dot[] = [];
  const lines: [Dot, Dot][] = [];
  for (const at of [-1, -1, 0]) {
    const from = busy[at] ?? switchboard;
    const to = pickAgent(ensemble, from, busy, random);
    if (!to) continue;
    busy.push(to);
    lines.push([from, to]);
  }
  return lines;
}
