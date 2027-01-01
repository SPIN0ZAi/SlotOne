(() => {
  const S = (window.SlotOne = window.SlotOne || {});

  /**
   * Renders up to 8 PlayStation-inspired memory card blocks.
   * Block height reflects save size, colour reflects health, and a top notch marks pinned saves.
   */
  S.renderMemoryBlocks = function renderMemoryBlocks(host, blocks) {
    if (!host) return;
    const list = Array.isArray(blocks) ? blocks.slice(0, 8) : [];
    host.replaceChildren();
    if (!list.length) {
      host.classList.add("hidden");
      return;
    }
    host.classList.remove("hidden");
    const maxBytes = Math.max(1, ...list.map((b) => Number(b.totalBytes ?? b.total_bytes ?? 0)));
    const fmtBytes = S.formatBytes || ((b) => `${b} B`);
    for (const b of list) {
      const bytes = Number(b.totalBytes ?? b.total_bytes ?? 0);
      const healthy = Boolean(b.isHealthy ?? b.is_healthy ?? true);
      const pinned = Boolean(b.pinned);
      const pct = Math.max(32, Math.round((bytes / maxBytes) * 100));

      const block = document.createElement("span");
      block.className = `mc-block ${healthy ? "ok" : "warn"}${pinned ? " pinned" : ""}`;
      block.style.height = `${pct}%`;
      block.title = `${healthy ? "Healthy" : "Needs check"} · ${fmtBytes(bytes)}${pinned ? " · Pinned" : ""}`;
      if (pinned) {
        const notch = document.createElement("span");
        notch.className = "mc-block-pin";
        block.appendChild(notch);
      }
      host.appendChild(block);
    }
  };
})();
