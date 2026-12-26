// Agent tabs with the owner's logins only, in every frame and worker before
// its own scripts (`local_network.rs`): sockets to this computer or the
// local network go nowhere. (The addresses are those of
// `agent::policy::is_private_host`.)
(() => {
  const { apply, construct, defineProperty, deleteProperty, getOwnPropertyDescriptor } = Reflect;
  const Str = String;
  const Num = Number;
  const Address = URL;
  const hostname = getOwnPropertyDescriptor(URL.prototype, "hostname").get;
  const test = RegExp.prototype.test;
  const exec = RegExp.prototype.exec;

  const names = /^[^.]*$|\.(localhost|local|lan|internal|home\.arpa|intranet|corp)$/;
  const isPrivate4 = (a, b) =>
    a === 0 || a === 10 || a === 127 ||
    (a === 100 && b >= 64 && b < 128) ||
    (a === 169 && b === 254) ||
    (a === 172 && b >= 16 && b < 32) ||
    (a === 192 && b === 168);
  // (`hostname` is in its one normal form: 0x7f.1 is 127.0.0.1 here.)
  const isLocal = (host) => {
    const v4 = apply(exec, /^(\d+)\.(\d+)\.\d+\.\d+\.?$/, [host]);
    if (v4) return isPrivate4(Num(v4[1]), Num(v4[2]));
    if (host[0] === "[") {
      const mapped = apply(exec, /^\[::ffff:([\da-f]+):[\da-f]+\]$/, [host]);
      if (mapped) return isPrivate4(Num(`0x${mapped[1]}`) >> 8, Num(`0x${mapped[1]}`) & 255);
      return apply(test, /^\[(::1?\]|f[cd]|fe[89ab])/, [host]);
    }
    return apply(test, names, [host[host.length - 1] === "." ? host.slice(0, -1) : host]);
  };

  // It fails as a socket to nowhere does: an error, then closed.
  const kept = (name, nowhere) => {
    const had = getOwnPropertyDescriptor(globalThis, name);
    if (!had || typeof had.value !== "function") return;
    const Real = had.value;
    const Kept = new Proxy(Real, {
      construct(real, args, target) {
        if (args.length) {
          args[0] = Str(args[0]);
          let host = "";
          try {
            host = apply(hostname, new Address(args[0], location.href), []);
          } catch {
            // (No address at all: the real one says so.)
          }
          if (host && isLocal(host)) args[0] = nowhere;
        }
        return construct(real, args, target);
      },
    });
    defineProperty(globalThis, name, { ...had, value: Kept });
    defineProperty(Real.prototype, "constructor", {
      ...getOwnPropertyDescriptor(Real.prototype, "constructor"),
      value: Kept,
    });
  };
  kept("WebSocket", "wss://blocked.invalid/");
  kept("WebTransport", "https://blocked.invalid/");
  // (One could be another tab's, started before anybody looked.)
  deleteProperty(globalThis, "SharedWorker");
})();
