(() => {
  const S = (window.SlotOne = window.SlotOne || {});

  S.formatDuration = function formatDuration(sec) {
    if (!sec || sec < 1) return "0m";
    const h = Math.floor(sec / 3600);
    const m = Math.floor((sec % 3600) / 60);
    if (h > 0) return `${h}h ${m}m`;
    if (m > 0) return `${m}m`;
    return `${sec}s`;
  };

  S.formatTimer = function formatTimer(sec) {
    const h = Math.floor(sec / 3600);
    const m = Math.floor((sec % 3600) / 60);
    const s = sec % 60;
    const pad = (n) => String(n).padStart(2, "0");
    return h > 0 ? `${pad(h)}:${pad(m)}:${pad(s)}` : `${pad(m)}:${pad(s)}`;
  };

  S.formatBytes = function formatBytes(bytes) {
    if (!bytes) return "0 B";
    const u = ["B", "KiB", "MiB", "GiB"];
    let i = 0;
    let v = bytes;
    while (v >= 1024 && i < u.length - 1) {
      v /= 1024;
      i++;
    }
    return `${i === 0 ? v : v.toFixed(1)} ${u[i]}`;
  };

  S.formatPlaytime = function formatPlaytime(raw) {
    if (!raw) return "";
    const m = String(raw).trim().match(/^(?:(\d+)\.)?(\d{1,2}):(\d{2}):(\d{2})/);
    if (!m) return String(raw);
    const days = parseInt(m[1] || "0", 10);
    const hours = days * 24 + parseInt(m[2], 10);
    const mins = parseInt(m[3], 10);
    if (hours > 0) return `${hours}h ${mins}m`;
    if (mins > 0) return `${mins}m`;
    return "<1m";
  };

  S.pluralFiles = function pluralFiles(n) {
    return `${n} ${n === 1 ? "file" : "files"}`;
  };

  S.relativeTime = function relativeTime(unix) {
    if (!unix) return "—";
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - unix);
    if (diff < 60) return "just now";
    if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
    if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
    const days = Math.floor(diff / 86400);
    if (days < 30) return `${days}d ago`;
    if (days < 365) return `${Math.floor(days / 30)}mo ago`;
    return `${Math.floor(days / 365)}y ago`;
  };

  S.greetingPrefix = function greetingPrefix() {
    const h = new Date().getHours();
    if (h < 12) return "Good morning";
    if (h < 18) return "Good afternoon";
    return "Good evening";
  };

  S.monogram = function monogram(name) {
    const stop = new Set(["the", "of", "and", "a", "an", "in", "on", "to", "for", "ps2", "memory", "card", "state", "slot"]);
    const rawWords = String(name || "?").replace(/[^a-zA-Z0-9\s]/g, " ").trim().split(/\s+/).filter(Boolean);
    const meaningful = rawWords.filter((w) => !stop.has(w.toLowerCase()));
    const words = meaningful.length >= 1 ? meaningful : rawWords;
    if (words.length >= 2) return (words[0][0] + words[1][0]).toUpperCase();
    return (words[0] || "?").slice(0, 2).toUpperCase();
  };

  S.hashHue = function hashHue(str) {
    let h = 2166136261;
    for (let i = 0; i < str.length; i++) {
      h ^= str.charCodeAt(i);
      h = Math.imul(h, 16777619);
    }
    return Math.abs(h) % 360;
  };

  S.posterGradient = function posterGradient(g) {
    const meta = (S.PLAT_META || {})[g.sourceKind];
    const hue = S.hashHue(g.gameName || g.gameId);
    const hue2 = (hue + 42) % 360;
    const base = meta ? meta.color : "#e85f60";
    return `radial-gradient(circle at 24% 18%, ${base}66, transparent 58%), linear-gradient(155deg, hsl(${hue}, 42%, 26%), hsl(${hue2}, 36%, 12%))`;
  };
})();
