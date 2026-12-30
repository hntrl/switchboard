/** How many pages it takes to show some products. */
export function pages(products, perPage) {
  return Math.floor(products / perPage);
}
