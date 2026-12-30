import { type APIRoute } from "astro";

import { drawPast, drawQueues } from "../../lib/ticks.ts";

/** The art of the homepage's feature cards, drawn when the site is built. */
const art: Record<string, () => string> = { queues: drawQueues, past: drawPast };

export const getStaticPaths = () => Object.keys(art).map((name) => ({ params: { name } }));

export const GET: APIRoute = ({ params }) => new Response(art[params["name"]!]!());
