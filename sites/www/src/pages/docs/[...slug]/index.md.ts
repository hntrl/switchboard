import { type APIRoute, type GetStaticPaths } from "astro";

import { getPages, type Page, toMarkdown } from "../../../lib/docs.ts";

export const getStaticPaths = (async () =>
  (await getPages()).map((page) => ({
    params: { slug: page.id },
    props: { page },
  }))) satisfies GetStaticPaths;

export const GET: APIRoute<{ page: Page }> = ({ props }) => new Response(toMarkdown(props.page));
