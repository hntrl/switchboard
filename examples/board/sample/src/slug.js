/** A product's name, for its URL. */
export function slug(name) {
  return name.toLowerCase().replace(" ", "-");
}
