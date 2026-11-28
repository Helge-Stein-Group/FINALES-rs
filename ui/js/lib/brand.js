// Branding: the name, mark, accent colour and sign-in text an
// administrator has set for this installation.

const DEFAULTS = { name: "finales", tagline: "Research requests and business processes, brokered in one place.", accent: null, logo: null, notice: "" };
let brand = { ...DEFAULTS };

export const current = () => brand;

function luminance(hex) {
  const channel = (i) => {
    const value = parseInt(hex.slice(i, i + 2), 16) / 255;
    return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
}

/** Contrast ratio (1 to 21) between two #rrggbb colours. */
export function contrast(a, b) {
  const [light, dark] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (light + 0.05) / (dark + 0.05);
}

/** Applies `next` (or what was loaded) to the page. */
export function apply(next) {
  if (next) brand = { ...DEFAULTS, ...next };
  const root = document.documentElement.style;
  if (brand.accent) {
    root.setProperty("--brand", brand.accent);
    // Text on the accent: whichever of white and near-black reads better.
    root.setProperty("--on-brand", contrast(brand.accent, "#ffffff") >= contrast(brand.accent, "#10131a") ? "#ffffff" : "#10131a");
  } else {
    root.removeProperty("--brand");
    root.removeProperty("--on-brand");
  }
  const theme = document.querySelector('meta[name="theme-color"]');
  if (theme) theme.setAttribute("content", brand.accent || "#1f4fb5");
  return brand;
}

const KEPT = "finales.brand";

export async function load() {
  try {
    const response = await fetch("/api/v1/branding", { headers: { accept: "application/json" } });
    if (response.ok) {
      const loaded = await response.json();
      try {
        localStorage.setItem(KEPT, JSON.stringify(loaded));
      } catch {
        // Not kept, then; it is loaded again next time.
      }
      return apply(loaded);
    }
  } catch {
    // The server cannot be reached: look as it did last time.
  }
  try {
    return apply(JSON.parse(localStorage.getItem(KEPT) || "null") || undefined);
  } catch {
    return apply();
  }
}
