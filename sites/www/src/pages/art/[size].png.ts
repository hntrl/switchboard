import type { APIRoute } from "astro";

import { drawEnsemble, PALETTE, sizes } from "../../lib/ensemble.ts";
import { encodePng } from "../../lib/png.ts";

/** The homepage's art, drawn when the site is built. */
export const getStaticPaths = () =>
  Object.entries(sizes).map(([size, props]) => ({ params: { size }, props }));

export const GET: APIRoute<(typeof sizes)["large"]> = ({ props }) =>
  new Response(new Uint8Array(encodePng(props.cells, drawEnsemble(props), PALETTE)));
