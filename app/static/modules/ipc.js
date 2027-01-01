(() => {
  const S = (window.SlotOne = window.SlotOne || {});
  let reqSeq = 1;
  const pending = new Map();

  S.PLAT_META = {
    all: { label: "All Games", short: "ALL", color: "#e85f60" },
    steam: { label: "Steam", short: "STM", color: "#38bdf8" },
    switch: { label: "Switch", short: "SW", color: "#f43f5e" },
    wiiu: { label: "Wii U", short: "WU", color: "#0ea5e9" },
    ps2: { label: "PS2", short: "PS2", color: "#6366f1" },
    ps1: { label: "PS1", short: "PS1", color: "#60a5fa" },
    ps3: { label: "PS3", short: "PS3", color: "#818cf8" },
    ps4: { label: "PS4", short: "PS4", color: "#2563eb" },
    psp: { label: "PSP", short: "PSP", color: "#a78bfa" },
    "gc-wii": { label: "GC / Wii", short: "GC", color: "#22d3ee" },
    retroarch: { label: "RetroArch", short: "RA", color: "#f59e0b" },
    "saved-games": { label: "Saved Games", short: "SG", color: "#10b981" },
    "my-games": { label: "My Games", short: "MG", color: "#14b8a6" },
    documents: { label: "Documents", short: "DOC", color: "#f97316" },
    epic: { label: "Epic", short: "EPC", color: "#94a3b8" },
    gog: { label: "GOG", short: "GOG", color: "#a855f7" },
    ea: { label: "EA App", short: "EA", color: "#fb7185" },
    battlenet: { label: "Battle.net", short: "BNET", color: "#38bdf8" },
    xbox: { label: "Xbox App", short: "XBOX", color: "#22c55e" },
    "steam-emu": { label: "Steam Emu", short: "EMU", color: "#f59e0b" },
    ubisoft: { label: "Ubisoft", short: "UBI", color: "#6366f1" },
    bottles: { label: "Bottles", short: "BTL", color: "#fbbf24" },
    installed: { label: "Installed", short: "EXE", color: "#fb7185" },
    custom: { label: "Custom", short: "CST", color: "#ec4899" },
  };

  S.ipc = function ipc(action, payload = {}) {
    const id = reqSeq++;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      window.ipc.postMessage(JSON.stringify({ id, action, ...payload }));
    });
  };

  window.__slotoneReceive = (msg) => {
    const entry = pending.get(msg.id);
    if (!entry) return;
    pending.delete(msg.id);
    if (msg.ok) entry.resolve(msg.data);
    else entry.reject(new Error(msg.error || "Unknown error"));
  };

  // Zero-flicker surgical in-place DOM patching — never replaces subtree DOM or hover states.
  S.el = function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  };

  S.safeArtCssUrl = function safeArtCssUrl(url) {
    if (!url) return null;
    const s = String(url).trim();
    return /^(slotoneart:|https?:\/\/slotoneart\.localhost\/)/.test(s)
      ? s.replace(/["'()\\\r\n]/g, "")
      : null;
  };

  S.createPlayIconSvg = function createPlayIconSvg() {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("width", "13");
    svg.setAttribute("height", "13");
    svg.setAttribute("fill", "currentColor");
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", "M8 5v14l11-7z");
    svg.appendChild(path);
    return svg;
  };
})();
