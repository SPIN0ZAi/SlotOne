(() => {
  const S = (window.SlotOne = window.SlotOne || {});

  S.snapshotHealthWarning = function snapshotHealthWarning(snap) {
    if (!snap) return null;
    if (snap.health_warning) return String(snap.health_warning);
    if (snap.healthWarning) return String(snap.healthWarning);
    if (snap.file_count === 0 || snap.fileCount === 0) {
      return "Empty save folder (0 files) — cannot replace last healthy backup";
    }
    if (snap.total_bytes === 0) {
      return "Save files total 0 bytes — cannot replace last healthy backup";
    }
    return null;
  };

  S.formatBackupWarningForPlayer = function formatBackupWarningForPlayer(rawWarning, snap = null) {
    const raw = String(rawWarning || "");
    if (!raw) return "";
    const fmtBytes = S.formatBytes || ((b) => `${b} B`);
    if (raw.includes("0 files") || snap?.file_count === 0 || snap?.fileCount === 0) {
      return "Save folder was empty (0 files). Your previous good save is still safe.";
    }
    if (raw.includes("total 0 bytes") || snap?.total_bytes === 0) {
      return "Save files were 0 B. Your previous good save is still safe.";
    }
    const shrunkMatch = raw.match(/\((\d+)\s*->\s*(\d+)\s*bytes/i);
    if (shrunkMatch) {
      const prevBytes = Number(shrunkMatch[1]);
      const curBytes = Number(shrunkMatch[2]);
      return `Save size dropped sharply (${fmtBytes(prevBytes)} → ${fmtBytes(curBytes)}). Check before using — your previous good save is still safe.`;
    }
    const filesMatch = raw.match(/\((\d+)\s*->\s*(\d+)\s*files/i);
    if (filesMatch) {
      return `File count dropped sharply (${filesMatch[1]} → ${filesMatch[2]} files). Check before using — your previous good save is still safe.`;
    }
    return raw.replace(/\bsnapshot\b/gi, "save");
  };

  S.shortWarningChipLabel = function shortWarningChipLabel(rawWarning, snap = null) {
    const raw = String(rawWarning || "");
    if (raw.includes("0 files") || raw.includes("total 0 bytes") || snap?.file_count === 0 || snap?.total_bytes === 0) {
      return "Empty save";
    }
    if (raw.includes("shrank sharply") || raw.includes("File count dropped")) {
      return "Smaller save";
    }
    return "Check save";
  };
})();
