// How a script of Foxlite's reaches it (`world.rs`, `connect`): a function
// that the DevTools protocol puts into the script's own world, a moment after
// the page is there. What is said before that waits for it.
const foxliteChannel = (name) => {
  const waiting = [];
  let send = null;
  Object.defineProperty(globalThis, name, {
    configurable: true,
    set(f) {
      // (It carries nothing yet while it is being put in place.)
      queueMicrotask(() => {
        send = f;
        for (const m of waiting.splice(0)) f(m);
      });
    },
  });
  return (m) => {
    if (send) send(m);
    else waiting.push(m);
  };
};
