/** Draws the homepage's art as SVG: a gradient made of ticks, each of them an event. */
import { type Artboard, CELL, getStrands, random } from "./strands.ts";

/** Each lane's colors from left to right. Together they make one gradient. */
const lanes = [
  ["#ffe0a0", "#ffc04d", "#ff9a26", "#fb7420"],
  ["#ff8a3d", "#f0512a", "#d62c1c", "#96121f"],
  ["#6b1026", "#260f18", "#0e0f16", "#131b45"],
  ["#17269a", "#1c45e6", "#4a7bff", "#a9c4ff"],
];

export interface Tick {
  column: number;
  row: number;
  color: string;
  /** How much of its cell it fills, 0 to 1. A negative size draws nothing. */
  size: number;
}

/** The color at `at` in a lane, 0 to 1. There are only a few, which keeps the file small. */
export function laneColor(lane: number, at: number): string {
  const stops = lanes[lane]!.map((hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)));
  const place = (Math.round(Math.min(1, Math.max(0, at)) * 12) / 12) * (stops.length - 1);
  const left = Math.min(stops.length - 2, Math.floor(place));
  const rgb = stops[left]!.map((from, channel) =>
    Math.round(from + (stops[left + 1]![channel]! - from) * (place - left)),
  );
  return `#${rgb.map((value) => value.toString(16).padStart(2, "0")).join("")}`;
}

export function drawTicks(width: number, height: number, ticks: Tick[], cell = CELL): string {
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

/** Events on their way to an agent. A cell with several strands takes the color of one of them. */
export function drawStrands(board: Artboard): string {
  const { width, height } = board;
  const next = random(4);
  const strands = getStrands(board);
  const rows = Math.ceil(height / CELL.height);
  const full = (strands.length * CELL.width) / (board.lanes[0]!.spread * 2 * board.lanes.length);
  const ticks: Tick[] = [];
  for (let row = 0; row < rows; row += 1) {
    const at = (row + 0.5) / rows;
    const cells = new Map<number, number[]>();
    for (const { lane, start, x } of strands) {
      if (at < start) continue;
      const column = Math.floor(x(at) / CELL.width);
      cells.set(column, [...(cells.get(column) ?? []), lane]);
    }
    for (const [column, found] of cells) {
      const lane = found[Math.floor(next() * found.length)]!;
      const { x, spread, to } = board.lanes[lane]!;
      // A lane's gradient settles as the lane does. Until then, any of its colors can turn up.
      const settled = Math.min(1, at / to) ** 3;
      const place = ((column + 0.5) * CELL.width - x) / (spread * 1.3) / 2 + 0.5;
      const color = laneColor(
        lane,
        settled * place + (1 - settled) * next() + (next() - 0.5) * 0.24,
      );
      const size = Math.sqrt(found.length / full) * 0.72 + next() * 0.3 - 0.12;
      if (column >= 0 && column * CELL.width < width)
        ticks.push({ column, row, color, size: Math.max(0, size) });
    }
  }
  return drawTicks(width, height, ticks);
}

const CARD = { columns: 80, rows: 13, cell: { width: 8, height: 16 } };

function drawCard(size: (column: number, row: number, noise: number) => number): string {
  const { columns, rows, cell } = CARD;
  const next = random(7);
  const ticks: Tick[] = [];
  for (let row = 0; row < rows; row += 1) {
    for (let column = 0; column < columns; column += 1) {
      const lane = Math.floor((row * 4) / rows);
      const color = laneColor(lane, column / columns + (next() - 0.5) * 0.3);
      ticks.push({ column, row, color, size: size(column, row, next()) });
    }
  }
  return drawTicks(columns * cell.width, rows * cell.height, ticks, cell);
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
