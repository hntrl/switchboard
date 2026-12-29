/** The homepage's art: an ensemble of agents, seated in rows around Switchboard, and the lines between them. */

/** Red, green and blue. An agent is shaded with the first on the second, which is the page's background. */
const [NAVY, PAPER] = [
  [28, 47, 102],
  [232, 237, 244],
] as const;

interface Layout {
  /** Where the rows are, seen from Switchboard: 0 is to its right, and a quarter turn is below it. */
  facing: number;
  /** How far away the first row is, and how far each row is from the one before, in pixels. */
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
    first: 76,
    step: 44,
    rows: 5,
    angle: [1.05, 0.68],
    gap: 32,
    radius: 10,
  },
  medium: { facing: 0, first: 116, step: 54, rows: 6, angle: [1.02, 0.8], gap: 36, radius: 12 },
  large: { facing: 0, first: 136, step: 60, rows: 8, angle: [1.02, 0.63], gap: 38, radius: 12 },
} satisfies Record<string, Layout>;

export type Size = keyof typeof layouts;

export interface Dot {
  x: number;
  y: number;
  radius: number;
}

export interface Ensemble {
  width: number;
  height: number;
  switchboard: Dot;
  agents: Dot[];
  /** How dark an agent is at a point, 0 to 1. */
  shade: (x: number, y: number) => number;
}

export function getEnsemble(size: Size): Ensemble {
  const { facing, first, step, rows, angle, gap, radius }: Layout = layouts[size];
  const switchboard = { x: 0, y: 0, radius: Math.round(radius * 1.65) };
  const agents: Dot[] = [];
  for (let row = 0; row < rows; row += 1) {
    const away = first + row * step;
    const half = angle[0] + ((angle[1] - angle[0]) * row) / (rows - 1);
    const last = Math.round((2 * half * away) / gap);
    for (let seat = 0; seat <= last; seat += 1) {
      const turn = half * ((2 * seat) / last - 1);
      agents.push({
        x: Math.round(Math.cos(facing + turn) * away),
        y: Math.round(Math.sin(facing + turn) * away),
        radius,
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
    /** It's darkest in the rows in the middle, and that wanders a little. */
    shade(x, y) {
      const [right, down] = [x - switchboard.x, y - switchboard.y];
      const row = (Math.hypot(right, down) - first) / step;
      const turn = Math.atan2(down, right) - facing;
      const light = (row - rows * 0.32 - Math.sin(turn * 1.6 + 0.5)) / (rows * 0.27);
      return 0.14 + 0.8 * Math.exp(-light * light);
    },
  };
}

/**
 * The agents as red, green, blue and alpha, with `density` pixels to each pixel of the page. The points of
 * their shading are one pixel each. What a point rounds off is passed on to the pixels after it, which
 * spaces the points evenly, and a little chance keeps them from lining up.
 */
export function drawAgents(ensemble: Ensemble, density: number, random: () => number) {
  const width = Math.ceil(ensemble.width * density);
  const height = Math.ceil(ensemble.height * density);
  const pixels = new Uint8ClampedArray(width * height * 4);
  for (const agent of ensemble.agents) {
    const [x, y, radius] = [agent.x * density, agent.y * density, agent.radius * density];
    const [left, right] = [Math.floor(x - radius), Math.ceil(x + radius)];
    let owed = new Float32Array(right - left + 2);
    for (let row = Math.floor(y - radius); row < Math.ceil(y + radius); row += 1) {
      const below = new Float32Array(owed.length);
      for (let column = left; column < right; column += 1) {
        // A pixel on the edge is partly covered.
        const cover = radius + 0.5 - Math.hypot(column + 0.5 - x, row + 0.5 - y);
        if (cover <= 0) continue;
        const at = column - left + 1;
        const shade = ensemble.shade(column / density, row / density) + owed[at]!;
        const filled = shade > 0.25 + random() * 0.5;
        const rest = shade - Number(filled);
        owed[at + 1]! += (rest * 7) / 16;
        below[at - 1]! += (rest * 3) / 16;
        below[at]! += (rest * 5) / 16;
        below[at + 1]! += rest / 16;
        const pixel = (row * width + column) * 4;
        pixels.set(filled ? NAVY : PAPER, pixel);
        pixels[pixel + 3] = cover * 255;
      }
      owed = below;
    }
  }
  return { width, height, pixels };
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
        return Math.hypot(dx, dy) < agent.radius + 2;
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

/** A small seeded generator, so that every build has the same still image. */
export function seeded(seed: number) {
  let state = seed;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}
