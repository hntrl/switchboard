/** Cents, as a price in dollars. */
export function format(cents) {
  return `$${cents / 100}`;
}
