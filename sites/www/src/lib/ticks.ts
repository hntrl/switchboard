/** Draws the art of the homepage's feature cards as SVG: rows of ticks, each of them an event. */

const CARD = { columns: 80, rows: 13, cell: { width: 8, height: 16 } };

/** Each lane's colors from left to right. */
const lanes = [
  ["#b9c6dc", "#93a4c3", "#6c7fa6", "#4a5672"],
  ["#ffb27a", "#fb8a3c", "#eb5500", "#a83c00"],
  ["#4a5672", "#2b3b66", "#1c2f66", "#0f1830"],
  ["#0c2f8a", "#0c47c9", "#1257ff", "#8fb0ff"],
];

interface Tick {
  column: number;
  row: number;
  color: string;
  /** How much of its cell it fills, 0 to 1. A negative size draws nothing. */
  size: number;
}

/** A small seeded generator, so that every build draws the same ticks. */
function seeded(seed: number): () => number {
  let state = seed;
  return () => {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}

/** The color at `at` in a lane, 0 to 1. There are only a few, which keeps the file small. */
function laneColor(lane: number, at: number): string {
  const stops = lanes[lane]!.map((hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)));
  const place = (Math.round(Math.min(1, Math.max(0, at)) * 12) / 12) * (stops.length - 1);
  const left = Math.min(stops.length - 2, Math.floor(place));
  const rgb = stops[left]!.map((from, channel) =>
    Math.round(from + (stops[left + 1]![channel]! - from) * (place - left)),
  );
  return `#${rgb.map((value) => value.toString(16).padStart(2, "0")).join("")}`;
}

function drawTicks(ticks: Tick[]): string {
  const { columns, rows, cell } = CARD;
  const [width, height] = [columns * cell.width, rows * cell.height];
  const paths = new Map<string, string>();
  for (const { column, row, color, size } of ticks) {
    if (size < 0) continue;
    const step = Math.min(4, Math.max(1, Math.round(size * 4)));
    const long = [0, 0.25, 0.5, 0.75, 0.88][step]! * cell.height;
    const thick = [0, 0.32, 0.55, 0.72, 0.8][step]! * cell.width;
    const attributes = `stroke="${color}" stroke-width="${+thick.toFixed(1)}"`;
    const x = (column + 0.5) * cell.width;
    const y = +((row + 0.5) * cell.height - long / 2).toFixed(1);
    paths.set(attributes, `${paths.get(attributes) ?? ""}M${x} ${y}v${+long.toFixed(1)}`);
  }
  const drawn = [...paths].map(([attributes, d]) => `<path ${attributes} d="${d}"/>`).join("");
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${width} ${height}" width="${width}" height="${height}">${drawn}</svg>`;
}

function drawCard(size: (column: number, row: number, noise: number) => number): string {
  const { columns, rows } = CARD;
  const next = seeded(7);
  const ticks: Tick[] = [];
  for (let row = 0; row < rows; row += 1) {
    for (let column = 0; column < columns; column += 1) {
      const lane = Math.floor((row * 4) / rows);
      const color = laneColor(lane, column / columns + (next() - 0.5) * 0.3);
      ticks.push({ column, row, color, size: size(column, row, next()) });
    }
  }
  return drawTicks(ticks);
}

/** Four queues. The second is stuck, and the others go on. */
export function drawQueues(): string {
  return drawCard((column, row, noise) => {
    if (row === 3 || row === 6 || row === 9) return -1;
    if (row > 3 && row < 6) return column < 34 ? 1 : -1;
    return 0.95 - Math.abs(Math.sin(column / 9 + row * 0.7)) * 0.75 + (noise - 0.5) * 0.4;
  });
}

/** The log, with everything after one position left out. */
export function drawPast(): string {
  return drawCard((column, _, noise) => (column < 50 ? 0.5 + noise * 0.5 : 0.05));
}
