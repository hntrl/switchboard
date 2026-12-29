import type { APIRoute } from "astro";

import { drawDots, getEnsemble, layouts, PALETTE, type Size } from "../../lib/ensemble.ts";
import { encodePng } from "../../lib/png.ts";

/** The dots of the homepage's art, drawn when the site is built. */
export const getStaticPaths = () => Object.keys(layouts).map((size) => ({ params: { size } }));

export const GET: APIRoute = ({ params }) => {
  const ensemble = getEnsemble(params["size"] as Size);
  return new Response(new Uint8Array(encodePng(ensemble.width, drawDots(ensemble), PALETTE)));
};
