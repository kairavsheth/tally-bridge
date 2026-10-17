// Display helpers for bank entries' transaction kinds and companies (shared
// by Classify Bank and the push screens).

/** Row background class by transaction kind. */
export function typeRowClass(t: string): string {
  switch (t) {
    case "contra":
      return "row-type-contra";
    case "fundTransfer":
      return "row-type-fund";
    case "crossPosting":
      return "row-type-xpost";
    default:
      return "row-type-normal";
  }
}

/** A stable bright hue (0–359) for a company, for colour-coded chips. */
export function companyHue(name: string): number {
  let h = 0;
  for (let i = 0; i < name.length; i++) h = (h * 31 + name.charCodeAt(i)) >>> 0;
  return h % 360;
}
