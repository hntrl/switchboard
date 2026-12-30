/** The products to order again: the ones with the least left, first. */
export function lowest(products, count) {
  return products
    .map(({ name, left }) => `${left} ${name}`)
    .toSorted()
    .slice(0, count);
}
