import type { APIRoute } from "astro";

import { tall, wide } from "../../lib/strands.ts";
import { drawPast, drawQueues, drawStrands } from "../../lib/ticks.ts";

/** The homepage's art, drawn when the site is built. */
const art: Record<string, () => string> = {
  wide: () => drawStrands(wide),
  tall: () => drawStrands(tall),
  queues: drawQueues,
  past: drawPast,
};

export const getStaticPaths = () => Object.keys(art).map((name) => ({ params: { name } }));

export const GET: APIRoute = ({ params }) => new Response(art[params.name!]!());
