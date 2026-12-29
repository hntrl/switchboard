import type { APIRoute } from "astro";

import { drawAgents, getEnsemble, layouts, seeded, type Size } from "../../lib/ensemble.ts";
import { encodePng } from "../../lib/png.ts";

/** The agents of the homepage's art, for a browser without JavaScript to draw them. */
export const getStaticPaths = () => Object.keys(layouts).map((size) => ({ params: { size } }));

export const GET: APIRoute = ({ params }) => {
  const { width, pixels } = drawAgents(getEnsemble(params["size"] as Size), 2, seeded(5));
  return new Response(new Uint8Array(encodePng(width, pixels)));
};
