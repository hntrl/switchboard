/** What everything in the cart costs, in cents. */
export function total(items) {
  return items.map(({ price, quantity }) => price * quantity).reduce((a, b) => a + b);
}
