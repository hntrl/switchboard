/** Someone's initials, for their avatar. */
export function initials(name) {
  return name
    .split(" ")
    .map((part) => part[0].toUpperCase())
    .join("");
}
