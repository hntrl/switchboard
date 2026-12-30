/** Whether a coupon still works on a day, such as 2030-06-30. */
export function isValid(coupon, day) {
  return day >= coupon.from && day < coupon.until;
}
