// Times of day the way this Mac shows them.
//
// WebKit's Intl knows the language only: with English and a German region, or
// with "24-hour time" switched in System Settings, it still says "1:48 PM".
// So the backend may tell (`home_sites` → `hour24`), and the answer is kept
// for the next page's first paint. Without it, the language decides.

const KEY = "hour24";

let hour24 = null; // true | false | null (not known)
try {
  hour24 = JSON.parse(localStorage.getItem(KEY));
} catch {
  // No storage: ask again next time.
}

/// A formatter for hours and minutes.
export function timeFormat() {
  const hourCycle = hour24 === null ? undefined : hour24 ? "h23" : "h12";
  return new Intl.DateTimeFormat([], { hour: "numeric", minute: "2-digit", hourCycle });
}

/// Take over what the backend said about this Mac's clock. True when it is
/// news: formatters made before are then out of date.
export function setHour24(on) {
  if (typeof on !== "boolean" || on === hour24) return false;
  hour24 = on;
  try {
    localStorage.setItem(KEY, JSON.stringify(on));
  } catch {
    // Fine: only this page knows.
  }
  return true;
}
