// The toolbar's profile badge: which profile this window belongs to (a dot
// in its colour, and its name where there is room). Only there when more
// than one profile exists — the backend sends `profile: null` otherwise —
// so with the built-in one alone the toolbar looks as it always did.

const badge = document.getElementById("profile-badge");
const label = badge.querySelector("span");

/**
 * @param {{onClick: (at: {x: number, y: number}) => void, fit: () => void}} o
 *   onClick: open the Profiles menu below the badge; fit: the toolbar's room
 *   changed.
 * @returns {{render: (p: {name: string, color: string} | null) => void}}
 */
export function createProfileBadge({ onClick, fit }) {
  let shown = "";
  badge.addEventListener("click", () => {
    const r = badge.getBoundingClientRect();
    onClick({ x: r.left, y: r.bottom + 6 });
  });
  return {
    render(p) {
      const key = p ? `${p.color}|${p.name}` : "";
      if (key === shown) return;
      shown = key;
      badge.hidden = !p;
      if (p) {
        badge.dataset.g = p.color;
        label.textContent = p.name;
        badge.title = `This window's profile: ${p.name} — logins and history are separate per profile`;
        badge.setAttribute("aria-label", `Profile: ${p.name}`);
      }
      fit();
    },
  };
}
