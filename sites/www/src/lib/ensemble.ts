/** Draws the homepage's art: a globe of agents, all alike, with one of them at work. */

/** The colors of the drawing's cells, by index. The first is transparent. */
export const PALETTE = ["#fff3e2", "#ff9a26", "#d62c1c", "#1c45e6"];

/** Its sizes in cells. A cell is two pixels wide on the page, and the drawing is never scaled. */
export const sizes = {
  small: { cells: 168, agents: 300 },
  medium: { cells: 220, agents: 420 },
  large: { cells: 304, agents: 620 },
};

type Vector = [number, number, number];

const LIGHT: Vector = [-0.45, -0.6, 0.66];
/** Roughly where the working agent is, seen from the front. */
const WORKING: Vector = [-0.3, 0.16, 0.94];

const dot = (a: Vector, b: Vector) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

/** Bayer's 8 by 8 matrix: how much shade a cell needs before it's filled, 0 to 1. */
function threshold(x: number, y: number): number {
  let order = 0;
  for (let bit = 0; bit < 3; bit += 1) {
    const [right, down] = [(x >> bit) & 1, (y >> bit) & 1];
    order = order * 4 + ((right ^ down) * 2 + down);
  }
  return (order + 0.5) / 64;
}

/** `count` points spread evenly over a sphere, tilted so that its poles don't show. */
function spread(count: number): Vector[] {
  const [sin, cos] = [Math.sin(0.6), Math.cos(0.6)];
  return Array.from({ length: count }, (_, index) => {
    const height = 1 - (2 * index + 1) / count;
    const ring = Math.sqrt(1 - height * height);
    const turn = index * Math.PI * (3 - Math.sqrt(5));
    const [x, z] = [ring * Math.cos(turn), ring * Math.sin(turn)];
    return [
      x * cos - (height * cos - z * sin) * sin,
      x * sin + (height * cos - z * sin) * cos,
      height * sin + z * cos,
    ];
  });
}

/** The drawing as a square of indexes into the palette, row by row. */
export function drawEnsemble({ cells, agents }: { cells: number; agents: number }): Uint8Array {
  const points = spread(agents);
  const working = points.reduce((best, point) =>
    dot(point, WORKING) > dot(best, WORKING) ? point : best,
  );
  /** The cosine of the angle an agent covers, which leaves a thin gap to the next one. */
  const edge = Math.cos(1.64 / Math.sqrt(agents));
  return Uint8Array.from({ length: cells * cells }, (_, at) => {
    const [column, row] = [at % cells, Math.floor(at / cells)];
    const x = ((column + 0.5) / cells) * 2 - 1;
    const y = ((row + 0.5) / cells) * 2 - 1;
    const depth = 1 - x * x - y * y;
    if (depth <= 0) return 0;
    const here: Vector = [x, y, Math.sqrt(depth)];
    const agent = points.find((point) => dot(point, here) > edge);
    if (!agent) return 0;
    if (agent === working) return 3;
    // From paper to orange, and then from orange to red.
    const shade = Math.min(2, Math.max(0.08, 1.9 - 1.85 * dot(here, LIGHT)));
    return Math.floor(shade) + (shade % 1 > threshold(column, row) ? 1 : 0);
  });
}
