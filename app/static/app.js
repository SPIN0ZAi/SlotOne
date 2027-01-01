(() => {
  const {
    PLAT_META,
    ipc,
    el,
    safeArtCssUrl,
    createPlayIconSvg,
    formatDuration,
    formatTimer,
    formatBytes,
    formatPlaytime,
    pluralFiles,
    relativeTime,
    greetingPrefix,
    monogram,
    posterGradient,
    snapshotHealthWarning,
    formatBackupWarningForPlayer,
    shortWarningChipLabel,
    renderMemoryBlocks,
  } = window.SlotOne;

  let allGames = [];
  let memoryCards = [];
  let recentSnapshots = [];
  let activeView = "home";
  let activePlatform = "all";
  let viewMode = "grid";
  let sortMode = "recent";
  let selectedGame = null;
  let heroIndex = 0;
  let heroPaused = false;
  let heroTimer = null;
  let showcaseOffset = 0;
  let artFetching = false;

  function syncDrawerHealthBanner(g, snaps = null) {
    const banner = document.getElementById("drawer-health-banner");
    if (!banner) return;
    let latestSnap = Array.isArray(snaps) && snaps.length > 0 ? snaps[0] : null;
    let warn = latestSnap ? snapshotHealthWarning(latestSnap) : (g?.latestHealthWarning || null);
    if (!warn && Array.isArray(g?.saveRoots)) {
      const rootWithWarn = g.saveRoots.find((r) => r.latestHealthWarning);
      if (rootWithWarn) warn = rootWithWarn.latestHealthWarning;
    }
    if (!warn) {
      banner.classList.add("hidden");
      banner.replaceChildren();
      return;
    }
    banner.replaceChildren(
      el("div", "drawer-health-title", "Latest backup looks empty or smaller than usual"),
      el("div", null, formatBackupWarningForPlayer(warn, latestSnap)),
    );
    banner.classList.remove("hidden");
  }

  function patchGameElements(g) {
    const esc = CSS.escape(g.gameId);
    document.querySelectorAll(`[data-game-id="${esc}"]`).forEach((el) => {
      if (g.coverUrl) {
        let img = el.querySelector("img.slotone-img");
        if (!img) {
          img = document.createElement("img");
          img.className = el.dataset.imgClass || "card-art slotone-img";
          img.classList.add("slotone-img");
          img.loading = "lazy";
          img.alt = g.gameName;
          const slot = el.querySelector(".img-slot") || el;
          slot.appendChild(img);
        }
        if (img.getAttribute("src") !== g.coverUrl) {
          img.src = g.coverUrl;
        }
      }
      const titleEl = el.querySelector(".patch-title");
      if (titleEl && titleEl.textContent !== g.gameName) {
        titleEl.textContent = g.gameName;
      }
    });
    if (selectedGame && selectedGame.gameId === g.gameId) {
      document.getElementById("drawer-title").textContent = g.gameName;
      syncDrawerHero(g);
    }
    const pool = featuredPool();
    const curHero = pool[heroIndex % Math.max(1, pool.length)];
    if (curHero && curHero.gameId === g.gameId && activeView === "home") {
      document.getElementById("hero-title").textContent = g.gameName;
      const hSrc = safeArtCssUrl(bestHeroSrc(g));
      if (hSrc) document.getElementById("hero-art").style.backgroundImage = `url("${hSrc}")`;
    }
  }

  let pillRaf = null;
  let lastProgress = null;
  const activeOps = new Map();
  let opPillTimer = null;

  function refreshOpStatusPill() {
    const pill = document.getElementById("op-status-pill");
    const txt = document.getElementById("op-status-text");
    if (!pill || !txt) return;
    if (activeOps.size === 0) {
      clearTimeout(opPillTimer);
      opPillTimer = null;
      pill.classList.add("hidden");
      return;
    }
    const labels = Array.from(activeOps.values());
    txt.textContent = labels[labels.length - 1] || "Working…";
    if (!opPillTimer && pill.classList.contains("hidden")) {
      opPillTimer = setTimeout(() => {
        opPillTimer = null;
        if (activeOps.size > 0) pill.classList.remove("hidden");
      }, 250);
    }
  }

  window.__slotoneEvent = (ev) => {
    if (!ev) return;
    if (ev.type === "op_progress") {
      const id = ev.opId;
      if (id !== undefined && id !== null) {
        if (ev.active) activeOps.set(id, ev.label || "Working…");
        else activeOps.delete(id);
        refreshOpStatusPill();
      }
      return;
    }
    if (ev.type === "artwork") {
      const g = allGames.find((x) => x.gameId === ev.gameId);
      if (g) {
        if (ev.coverUrl) g.coverUrl = ev.coverUrl;
        if (ev.heroUrl) g.heroUrl = ev.heroUrl;
        if (ev.resolvedTitle) g.gameName = ev.resolvedTitle;
        patchGameElements(g);
      }
      lastProgress = `${ev.done}/${ev.total}`;
      if (!pillRaf) {
        pillRaf = requestAnimationFrame(() => {
          pillRaf = null;
          const pill = document.getElementById("art-status-pill");
          const txt = document.getElementById("art-status-text");
          pill.classList.remove("hidden");
          txt.textContent = `Art ${lastProgress}`;
        });
      }
    } else if (ev.type === "artwork_done") {
      artFetching = false;
      document.getElementById("art-status-pill").classList.add("hidden");
      showToast(`Artwork synced (${ev.found} updated).`);
    } else if (ev.type === "store_meta") {
      if (selectedGame && selectedGame.gameId === ev.gameId) renderStoreMeta(selectedGame, ev.store);
    } else if (ev.type === "session_ended") {
      const g = allGames.find((x) => x.gameId === ev.gameId);
      if (g) {
        g.totalPlayedSeconds = ev.totalSeconds || g.totalPlayedSeconds;
        g.activeSinceUnix = null;
      }
      if (selectedGame && selectedGame.gameId === ev.gameId) {
        document.getElementById("session-banner").classList.add("hidden");
        document.getElementById("meta-played").textContent = formatDuration(ev.totalSeconds || 0);
        document.getElementById("meta-last-played").textContent = ev.lastPlayedUtc ? ev.lastPlayedUtc.slice(0, 16).replace("T", " ") : "Just now";
        showToast(`Session saved (${formatDuration(ev.totalSeconds || 0)} total).`);
      }
    } else if (ev.type === "rescue_progress") {
      const box = document.getElementById("rescue-progress-box");
      box.classList.remove("hidden");
      const pct = ev.total ? Math.round((ev.done / ev.total) * 100) : 0;
      document.getElementById("rescue-progress-label").textContent = ev.phase === "export" ? "Packing PC Rescue ZIP…" : "Restoring saves onto this PC…";
      document.getElementById("rescue-progress-pct").textContent = `${pct}%`;
      document.getElementById("rescue-bar-fill").style.width = `${pct}%`;
      document.getElementById("rescue-progress-sub").textContent = `[${ev.done}/${ev.total}] ${ev.name}`;
    } else if (ev.type === "rescue_export_done") {
      document.getElementById("rescue-progress-box").classList.add("hidden");
      const done = document.getElementById("rescue-done-box");
      done.classList.remove("hidden");
      if (ev.ok) {
        const r = ev.report;
        const pathCode = el("code", null, r.archive_path);
        pathCode.style.fontSize = "11px";
        pathCode.style.opacity = ".8";
        done.replaceChildren(
          el("strong", null, "All set to format safely!"),
          document.createElement("br"),
          document.createTextNode("Packed "),
          el("strong", null, `${r.games_packed} games`),
          document.createTextNode(` (${r.files_packed} files) · ${formatBytes(r.raw_bytes)} raw → `),
          el("strong", null, `${formatBytes(r.archive_bytes)} ZIP`),
          document.createElement("br"),
          pathCode,
        );
        launchConfetti();
        showToast(`Rescue ZIP created (${formatBytes(r.archive_bytes)})!`);
      } else {
        done.textContent = `Export failed: ${ev.error}`;
      }
    } else if (ev.type === "rescue_restore_done") {
      document.getElementById("rescue-progress-box").classList.add("hidden");
      document.getElementById("rescue-preview-box").classList.add("hidden");
      const done = document.getElementById("rescue-done-box");
      done.classList.remove("hidden");
      if (ev.ok) {
        const r = ev.report;
        done.replaceChildren(
          el("strong", null, "Welcome back! Everything is restored."),
          document.createElement("br"),
          document.createTextNode("Restored "),
          el("strong", null, `${r.games_restored} games`),
          document.createTextNode(` (${r.files_restored} files) · Created `),
          el("strong", null, String(r.dirs_created)),
          document.createTextNode(` missing folder(s) · ${r.safety_snapshots} safety backup(s) · ${r.checksum_errors.length} checksum error(s).`),
        );
        launchConfetti();
        scan(true);
      } else {
        done.textContent = `Restore failed: ${ev.error}`;
      }
    } else if (ev.type === "drag_state") {
      document.getElementById("drop-overlay").classList.toggle("hidden", !ev.active);
    } else if (ev.type === "file_dropped") {
      document.getElementById("drop-overlay").classList.add("hidden");
      const first = (ev.paths || [])[0];
      if (first) {
        const lockGid = !document.getElementById("detail-drawer").classList.contains("hidden") && selectedGame && selectedGame.hasSave !== false
          ? selectedGame.gameId
          : null;
        openInstallModal(first, lockGid);
      }
    } else if (ev.type === "save_inspect_done" || ev.type === "community_download_done" || ev.type === "nxm_ready") {
      document.getElementById("install-busy").classList.add("hidden");
      if (ev.ok && ev.preview) {
        renderInstallPreview(ev.preview);
      } else {
        const alerts = document.getElementById("install-alerts");
        alerts.replaceChildren();
        const box = document.createElement("div");
        box.className = "install-alert danger";
        box.textContent = ev.error || "Could not inspect save archive.";
        alerts.appendChild(box);
        if (ev.type === "nxm_ready" && ev.link) {
          const hint = document.createElement("div");
          hint.className = "install-alert warn";
          hint.textContent = `Received Nexus link for ${ev.link.game_domain} (mod #${ev.link.mod_id}, file #${ev.link.file_id}). Add your Nexus Mods personal API key in Settings or download the archive and drop it here.`;
          alerts.appendChild(hint);
        }
      }
    } else if (ev.type === "save_apply_done") {
      document.getElementById("install-busy").classList.add("hidden");
      const done = document.getElementById("install-done-box");
      done.classList.remove("hidden");
      done.replaceChildren();
      if (ev.ok && ev.report) {
        const r = ev.report;
        document.getElementById("install-preview-box").classList.add("hidden");
        const title = document.createElement("strong");
        title.textContent = `Installed ${r.files_installed} file(s) for ${r.game_name}!`;
        const meta = document.createElement("div");
        meta.style.marginTop = "4px";
        meta.style.fontSize = "12px";
        meta.textContent = `${formatBytes(r.bytes_installed)} written → ${r.target_path}`;
        done.append(title, meta);
        if (r.safety_snapshot_id) {
          saveActiveTrial(r.game_id, r.game_name, r.safety_snapshot_id);
          if (selectedGame && selectedGame.gameId === r.game_id) {
            renderTrialBanner(selectedGame);
          }
          const undoRow = document.createElement("div");
          undoRow.style.marginTop = "10px";
          const undoBtn = document.createElement("button");
          undoBtn.type = "button";
          undoBtn.className = "btn-glass-sm";
          undoBtn.textContent = "Back to my save";
          undoBtn.addEventListener("click", async () => {
            try {
              await ipc("restore", { gameId: r.game_id, snapshotId: r.safety_snapshot_id });
              clearActiveTrial(r.game_id);
              if (selectedGame && selectedGame.gameId === r.game_id) {
                renderTrialBanner(selectedGame);
              }
              showToast(`Restored original save for ${r.game_name}.`);
              undoBtn.disabled = true;
              undoBtn.textContent = "Original Restored ✓";
              await scan(false);
            } catch (err) {
              showToast(`Undo failed: ${err.message}`);
            }
          });
          undoRow.appendChild(undoBtn);
          done.appendChild(undoRow);
        }
        showToast(`Save installed for ${r.game_name}!`);
        scan(false);
      } else {
        done.textContent = `Install failed: ${ev.error || "Unknown error"}`;
      }
    } else if (ev.type === "community_saves_done") {
      if (selectedGame && selectedGame.gameId === ev.gameId) {
        renderCommunitySaves(selectedGame, ev.result);
      }
    } else if (ev.type === "game_local_info") {
      if (selectedGame && selectedGame.gameId === ev.gameId) {
        const parts = [ev.diskSize, ev.version ? `v${ev.version}` : null].filter(Boolean);
        document.getElementById("meta-disk-ver").textContent = parts.length ? parts.join(" · ") : (selectedGame.totalFormatted || "—");
        if (ev.installedUtc) document.getElementById("meta-mtime").textContent = ev.installedUtc.slice(0, 10);
      }
    } else if (ev.type === "game_files_done") {
      if (selectedGame && selectedGame.gameId === ev.gameId) {
        renderSaveFilesList(ev.files || []);
      }
    }
  };

  let installSourcePath = null;
  let installCandidates = [];
  let loadedCommunityGameId = null;
  let lastCommunityResult = null;
  let activeCommTag = "all";

  function loadActiveTrials() {
    try {
      return JSON.parse(localStorage.getItem("slotone.activeTrials") || "{}");
    } catch (_) { return {}; }
  }
  function saveActiveTrial(gameId, gameName, snapshotId) {
    const trials = loadActiveTrials();
    trials[gameId] = { gameName, snapshotId };
    try { localStorage.setItem("slotone.activeTrials", JSON.stringify(trials)); } catch (_) {}
  }
  function clearActiveTrial(gameId) {
    const trials = loadActiveTrials();
    delete trials[gameId];
    try { localStorage.setItem("slotone.activeTrials", JSON.stringify(trials)); } catch (_) {}
  }
  function renderTrialBanner(g) {
    const banner = document.getElementById("comm-trial-banner");
    const text = document.getElementById("comm-trial-text");
    const btn = document.getElementById("btn-comm-trial-undo");
    if (!banner || !text || !btn || !g) return;
    const trial = loadActiveTrials()[g.gameId];
    if (!trial) {
      banner.classList.add("hidden");
      return;
    }
    text.textContent = `Trial save active for ${g.gameName}. Your original save is backed up (${trial.snapshotId}).`;
    banner.classList.remove("hidden");
    btn.onclick = async () => {
      try {
        await ipc("restore", { gameId: g.gameId, snapshotId: trial.snapshotId });
        clearActiveTrial(g.gameId);
        renderTrialBanner(g);
        showToast(`Restored your original save for ${g.gameName}!`);
        await scan(false);
      } catch (err) {
        showToast(`Restore failed: ${err.message}`);
      }
    };
  }

  function openInstallModal(sourcePath = null, targetGameId = null) {
    const dlg = document.getElementById("install-save-dialog");
    document.getElementById("install-alerts").replaceChildren();
    document.getElementById("install-preview-box").classList.add("hidden");
    document.getElementById("install-done-box").classList.add("hidden");
    document.getElementById("install-busy").classList.add("hidden");
    if (!dlg.open) dlg.showModal();
    if (sourcePath) {
      installSourcePath = sourcePath;
      document.getElementById("install-busy").classList.remove("hidden");
      document.getElementById("install-busy-label").textContent = "Scanning archive safely & matching your library…";
      ipc("inspect_save_install", { sourcePath, targetGameId }).catch((err) => {
        document.getElementById("install-busy").classList.add("hidden");
        showToast(`Inspect error: ${err.message}`);
      });
    }
  }

  function renderInstallPreview(preview) {
    installSourcePath = preview.source_path;
    const alerts = document.getElementById("install-alerts");
    alerts.replaceChildren();
    if (preview.blocked_dangerous && preview.blocked_dangerous.length) {
      const box = document.createElement("div");
      box.className = "install-alert danger";
      box.textContent = `Blocked ${preview.blocked_dangerous.length} executable/script file(s) for your safety: ${preview.blocked_dangerous.join(", ")}`;
      alerts.appendChild(box);
    }
    if (preview.lock_warning) {
      const box = document.createElement("div");
      box.className = "install-alert warn";
      box.textContent = preview.lock_warning;
      alerts.appendChild(box);
    }

    const candidates = preview.candidates || [];
    installCandidates = candidates;
    const select = document.getElementById("install-target-select");
    select.replaceChildren();
    if (!candidates.length) {
      // Fall back to all save-bearing games so the user can always pick manually
      allGames.filter((g) => g.hasSave !== false).forEach((g) => {
        installCandidates.push({
          game_id: g.gameId,
          game_name: g.gameName,
          source_app: g.sourceApp || g.sourceKind,
          target_path: g.path,
          confidence: 0,
          reasons: ["Manual selection (no automatic match)"],
          stripped_wrappers: [],
          remapped_ids: [],
          file_mappings: [],
        });
      });
    }

    installCandidates.forEach((c, idx) => {
      const opt = document.createElement("option");
      opt.value = String(idx);
      const badge = c.confidence > 0 ? `${c.confidence}% · ` : "";
      opt.textContent = `${badge}${c.game_name} (${c.source_app})`;
      select.appendChild(opt);
    });

    const summary = document.getElementById("install-summary");
    summary.textContent = `${preview.source_kind.toUpperCase()} · ${preview.total_staged_files} safe file(s) · ${formatBytes(preview.total_bytes)}${preview.skipped_noise.length ? ` · Skipped ${preview.skipped_noise.length} README/junk` : ""}`;
    document.getElementById("install-preview-box").classList.remove("hidden");
    updateInstallCandidateDetails(0);
  }

  function updateInstallCandidateDetails(idx) {
    const c = installCandidates[idx];
    if (!c) return;
    const chips = document.getElementById("install-reasons");
    chips.replaceChildren();
    (c.reasons || []).forEach((r) => {
      const sp = document.createElement("span");
      sp.className = "chip chip-ok";
      sp.textContent = r;
      chips.appendChild(sp);
    });
    (c.stripped_wrappers || []).forEach((w) => {
      const sp = document.createElement("span");
      sp.className = "chip";
      sp.textContent = `Stripped: ${w}/`;
      chips.appendChild(sp);
    });
    (c.remapped_ids || []).forEach(([from, to]) => {
      const sp = document.createElement("span");
      sp.className = "chip";
      sp.textContent = `ID: ${from} → ${to}`;
      chips.appendChild(sp);
    });
    document.getElementById("install-dest-path").textContent = `Target: ${c.target_path}`;
    const list = document.getElementById("install-file-list");
    list.replaceChildren();
    const files = c.file_mappings || [];
    if (!files.length) {
      const note = document.createElement("div");
      note.className = "muted";
      note.style.fontSize = "11.5px";
      note.textContent = "Preview mapping will be computed automatically when you apply.";
      list.appendChild(note);
    } else {
      files.slice(0, 50).forEach((m) => {
        const row = document.createElement("div");
        row.className = "rescue-row";
        const left = document.createElement("span");
        left.textContent = m.archive_rel;
        const right = document.createElement("code");
        right.textContent = `→ ${m.dest_rel} (${formatBytes(m.size_bytes)})`;
        row.append(left, right);
        list.appendChild(row);
      });
      if (files.length > 50) {
        const more = document.createElement("div");
        more.className = "muted";
        more.style.fontSize = "11px";
        more.textContent = `+ ${files.length - 50} more file(s)…`;
        list.appendChild(more);
      }
    }
  }

  function loadCommunitySavesForGame(g, force = false, customQuery = "") {
    if (!g) return;
    if (!force && !customQuery && loadedCommunityGameId === g.gameId) return;
    loadedCommunityGameId = g.gameId;
    const status = document.getElementById("comm-status");
    const list = document.getElementById("comm-list");
    const q = (customQuery || document.getElementById("comm-search-input")?.value || "").trim();
    status.textContent = `Searching GameBanana & open-source save repositories for ${q || g.gameName}…`;
    list.replaceChildren();
    ipc("search_community_saves", {
      gameId: g.gameId,
      gameName: g.gameName,
      query: q || null,
      sourceKind: g.sourceKind,
      externalId: g.externalId || null,
    }).catch((err) => {
      status.textContent = `Search failed: ${err.message}`;
    });
  }

  function renderCommunitySaves(g, result) {
    lastCommunityResult = result;
    renderTrialBanner(g);
    const status = document.getElementById("comm-status");
    const list = document.getElementById("comm-list");
    list.replaceChildren();
    const allItems = (result && result.items) || [];
    const items = activeCommTag === "all"
      ? allItems
      : allItems.filter((it) => Array.isArray(it.tags) && it.tags.includes(activeCommTag));
    const provs = ((result && result.providers_checked) || []).join(", ");
    if (!allItems.length) {
      status.textContent = `Nothing found on ${provs}. Open Nexus Mods / GameBanana / Archive.org above and drop the downloaded file here.`;
    } else if (!items.length) {
      status.textContent = `No saves match filter "${activeCommTag}" (${allItems.length} total found across ${provs}).`;
    } else {
      status.textContent = `Found ${items.length} save pack(s) across ${provs}. Downloads open the safety preview first.`;
    }

    if (result && result.notes && result.notes.length) {
      const note = document.createElement("div");
      note.className = "muted";
      note.style.fontSize = "11px";
      note.textContent = result.notes.join(" · ");
      list.appendChild(note);
    }

    items.forEach((item) => {
      const card = document.createElement("div");
      card.className = "comm-card";
      const info = document.createElement("div");
      info.className = "comm-info";
      const title = document.createElement("div");
      title.className = "comm-title";
      title.textContent = item.title;
      const meta = document.createElement("div");
      meta.className = "comm-meta";
      const pChip = document.createElement("span");
      pChip.className = "chip";
      pChip.textContent = item.provider;
      meta.appendChild(pChip);
      if (Array.isArray(item.tags)) {
        item.tags.forEach((tag) => {
          const tChip = document.createElement("span");
          tChip.className = "chip";
          tChip.textContent = tag;
          meta.appendChild(tChip);
        });
      }
      if (item.account_bound_warning) {
        const wChip = document.createElement("span");
        wChip.className = "chip";
        wChip.textContent = "⚠ Account-bound";
        meta.appendChild(wChip);
      }
      const parts = [item.author];
      if (item.platform) parts.push(item.platform);
      if (item.game_version) parts.push(item.game_version);
      if (item.date) parts.push(item.date);
      if (item.size_bytes) parts.push(formatBytes(item.size_bytes));
      if (item.likes) parts.push(`♥ ${item.likes}`);
      if (item.note) parts.push(item.note);
      const txt = document.createElement("span");
      txt.textContent = parts.join(" · ");
      meta.appendChild(txt);
      info.append(title, meta);

      const acts = document.createElement("div");
      acts.className = "comm-actions";
      const pgBtn = document.createElement("button");
      pgBtn.type = "button";
      pgBtn.className = "btn-glass-sm";
      pgBtn.style.padding = "5px 9px";
      pgBtn.style.fontSize = "11.5px";
      pgBtn.textContent = "Page ↗";
      pgBtn.addEventListener("click", () => ipc("open_url", { url: item.page_url }).catch((e) => showToast(e.message)));

      const dlBtn = document.createElement("button");
      dlBtn.type = "button";
      dlBtn.className = "btn-coral";
      dlBtn.style.padding = "5px 11px";
      dlBtn.style.fontSize = "11.5px";
      dlBtn.textContent = "Try Safely";
      dlBtn.addEventListener("click", () => {
        openInstallModal(null, g.hasSave !== false ? g.gameId : null);
        document.getElementById("install-safety-check").checked = true;
        document.getElementById("install-busy").classList.remove("hidden");
        document.getElementById("install-busy-label").textContent = `Downloading from ${item.provider} & checking safety…`;
        ipc("download_community_save", {
          item,
          targetGameId: g.hasSave !== false ? g.gameId : null,
        }).catch((err) => {
          document.getElementById("install-busy").classList.add("hidden");
          showToast(`Download failed: ${err.message}`);
        });
      });

      acts.append(pgBtn, dlBtn);
      card.append(info, acts);
      list.appendChild(card);
    });
  }

  let pendingRescueZip = null;
  function launchConfetti() {
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const canvas = document.getElementById("confetti-canvas");
    if (!canvas) return;
    canvas.classList.remove("hidden");
    const ctx = canvas.getContext("2d");
    const w = (canvas.width = canvas.offsetWidth || 600);
    const h = (canvas.height = canvas.offsetHeight || 420);
    const colors = ["#ff7f76", "#fce3cf", "#8b6ff7", "#34d399", "#fbbf24", "#ffffff"];
    const pieces = Array.from({ length: 70 }, () => ({
      x: Math.random() * w,
      y: -10 - Math.random() * 80,
      vx: (Math.random() - 0.5) * 4,
      vy: 2 + Math.random() * 4,
      size: 4 + Math.random() * 6,
      color: colors[Math.floor(Math.random() * colors.length)],
      rot: Math.random() * Math.PI,
    }));
    let frames = 0;
    const step = () => {
      frames++;
      ctx.clearRect(0, 0, w, h);
      for (const p of pieces) {
        p.x += p.vx; p.y += p.vy; p.rot += 0.1;
        ctx.save(); ctx.translate(p.x, p.y); ctx.rotate(p.rot);
        ctx.fillStyle = p.color; ctx.fillRect(-p.size / 2, -p.size / 2, p.size, p.size * 0.65);
        ctx.restore();
      }
      if (frames < 110) requestAnimationFrame(step);
      else canvas.classList.add("hidden");
    };
    requestAnimationFrame(step);
  }

  async function openRescueModal(autoPick = false) {
    const dlg = document.getElementById("rescue-dialog");
    document.getElementById("rescue-done-box").classList.add("hidden");
    document.getElementById("rescue-preview-box").classList.add("hidden");
    document.getElementById("rescue-progress-box").classList.add("hidden");
    if (!dlg.open) dlg.showModal();
    if (autoPick) await pickAndPreviewRescue();
  }

  async function startRescueExport() {
    document.getElementById("rescue-done-box").classList.add("hidden");
    document.getElementById("rescue-preview-box").classList.add("hidden");
    try {
      const res = await ipc("export_rescue");
      if (res.cancelled) return;
      document.getElementById("rescue-progress-box").classList.remove("hidden");
      document.getElementById("rescue-progress-label").textContent = "Starting PC Rescue backup…";
    } catch (err) { showToast(`Export error: ${err.message}`); }
  }

  async function pickAndPreviewRescue() {
    try {
      const res = await ipc("preview_rescue");
      if (res.cancelled) return;
      pendingRescueZip = res.zipPath;
      const p = res.preview;
      document.getElementById("rescue-summary").textContent =
        `From ${p.source_host} (${p.created_utc.slice(0, 10)}) — ${p.total_games} games · ${p.total_files} files · ${formatBytes(p.total_raw_bytes)}`;
      const list = document.getElementById("rescue-preview-list");
      list.replaceChildren();
      p.games.slice(0, 40).forEach((g) => {
        const row = document.createElement("div"); row.className = "rescue-row";
        const left = el("span");
        left.append(el("strong", null, g.game_name), document.createTextNode(` (${g.file_count})`));
        const right = el("code", null, `${g.will_create_dir ? "[NEW] " : ""}${g.destination_path}`);
        row.append(left, right);
        list.appendChild(row);
      });
      if (p.games.length > 40) {
        const more = document.createElement("div"); more.className = "muted"; more.style.fontSize = "11px";
        more.textContent = `+ ${p.games.length - 40} more game(s)…`;
        list.appendChild(more);
      }
      document.getElementById("rescue-preview-box").classList.remove("hidden");
    } catch (err) { showToast(`Invalid Rescue Pack: ${err.message}`); }
  }

  let liveTimerInterval = null;
  function syncLiveTimer(g) {
    clearInterval(liveTimerInterval);
    const banner = document.getElementById("session-banner");
    if (!g || !g.activeSinceUnix) { banner.classList.add("hidden"); return; }
    banner.classList.remove("hidden");
    const tick = () => {
      const elapsed = Math.max(0, Math.floor(Date.now() / 1000) - g.activeSinceUnix);
      document.getElementById("session-live-timer").textContent = formatTimer(elapsed);
    };
    tick();
    liveTimerInterval = setInterval(tick, 1000);
  }

  let toastTimer = null;
  function showToast(text) {
    const el = document.getElementById("toast");
    el.textContent = text;
    el.classList.remove("hidden");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => el.classList.add("hidden"), 3400);
  }

  function bestHeroSrc(g) {
    return g.heroUrl || g.coverUrl || null;
  }

  function buildCoverEl(g) {
    const frag = document.createDocumentFragment();
    const fb = document.createElement("div");
    fb.className = "card-fallback img-slot";
    fb.style.background = posterGradient(g);
    fb.append(
      el("div", "card-monogram", monogram(g.gameName)),
      el("div", "card-fallback-label", g.sourceApp || g.sourceKind),
    );
    if (g.coverUrl) {
      const img = document.createElement("img");
      img.className = "card-art slotone-img";
      img.loading = "lazy";
      img.alt = g.gameName;
      img.src = g.coverUrl;
      img.onerror = () => img.remove();
      fb.appendChild(img);
    }
    frag.appendChild(fb);
    return frag;
  }

  function switchView(view) {
    activeView = view;
    document.querySelectorAll(".rail-btn").forEach((b) => b.classList.toggle("active", b.dataset.view === view));
    document.getElementById("view-home-panel").classList.toggle("hidden", view !== "home");
    document.getElementById("view-library-panel").classList.toggle("hidden", view !== "library" && view !== "backed");
    document.getElementById("view-health-panel").classList.toggle("hidden", view !== "health");
    document.getElementById("view-settings-panel").classList.toggle("hidden", view !== "settings");

    if (view === "home") { renderHome(); startHeroTimer(); }
    else stopHeroTimer();
    if (view === "library" || view === "backed") { renderPlatformChips(); renderLibrary(); }
    if (view === "settings") loadSettings();
  }

  function featuredPool() {
    // Diverse selection preferring games with wide hero art first, then posters
    const heroes = allGames.filter((g) => g.heroUrl);
    const posters = allGames.filter((g) => !g.heroUrl && g.coverUrl);
    const combined = [...heroes, ...posters];
    const pool = combined.length >= 4 ? combined : allGames;
    return pool.slice(0, 12);
  }

  function stopHeroTimer() {
    if (heroTimer) { clearInterval(heroTimer); heroTimer = null; }
  }

  function startHeroTimer() {
    stopHeroTimer();
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    heroTimer = setInterval(() => {
      if (heroPaused || activeView !== "home" || !document.getElementById("detail-drawer").classList.contains("hidden")) return;
      const pool = featuredPool().slice(0, 6);
      if (pool.length <= 1) return;
      advanceHero((heroIndex + 1) % pool.length);
    }, 6000);
  }

  function advanceHero(nextIdx) {
    const card = document.getElementById("hero-card");
    card.classList.add("fading");
    setTimeout(() => {
      heroIndex = nextIdx;
      renderHeroOnly();
      card.classList.remove("fading");
    }, 180);
  }

  function renderHeroOnly() {
    if (!allGames.length) return;
    const pool = featuredPool();
    const heroGames = pool.slice(0, 6);
    heroIndex = heroIndex % heroGames.length;
    const hero = heroGames[heroIndex];

    const heroArt = document.getElementById("hero-art");
    const hSrc = bestHeroSrc(hero);
    heroArt.style.backgroundImage = hSrc ? `url("${hSrc}")` : posterGradient(hero);

    document.getElementById("hero-status-pill").textContent = hero.snapshotCount > 0 ? `Backed Up · ${hero.snapshotCount}` : "Recent";
    document.getElementById("hero-plat-pill").textContent = hero.sourceApp || hero.sourceKind;
    document.getElementById("hero-play-badge").classList.toggle("hidden", !hero.canPlay);
    document.getElementById("hero-cta-play").classList.toggle("hidden", !hero.canPlay);
    document.getElementById("hero-cta-play").onclick = () => launchGame(hero);

    document.getElementById("hero-title").textContent = hero.gameName;
    document.getElementById("hero-desc").textContent = `${pluralFiles(hero.fileCount)} · ${hero.totalFormatted} · Last saved ${relativeTime(hero.lastModifiedUnix)}${hero.playtime ? ` · Played ${formatPlaytime(hero.playtime)}` : ""} — ${hero.path}`;

    const miniStack = document.getElementById("hero-mini-stack");
    miniStack.replaceChildren();
    pool.slice(0, 3).forEach((g) => {
      const av = document.createElement("div");
      av.className = "hero-mini-av"; av.style.background = posterGradient(g);
      if (g.coverUrl) {
        const im = document.createElement("img");
        im.src = g.coverUrl; im.alt = "";
        im.onerror = () => { av.textContent = monogram(g.gameName); };
        av.appendChild(im);
      } else av.textContent = monogram(g.gameName);
      miniStack.appendChild(av);
    });

    document.getElementById("hero-cta-snap").onclick = () => takeSnapshot(hero);
    document.getElementById("hero-cta-open").onclick = () => openDrawer(hero);

    const dotsHost = document.getElementById("hero-dots");
    dotsHost.replaceChildren();
    heroGames.forEach((_, idx) => {
      const d = document.createElement("button");
      d.type = "button";
      d.className = "hero-dot" + (idx === heroIndex ? " active" : "");
      d.setAttribute("aria-label", `Show featured game ${idx + 1}`);
      d.addEventListener("click", () => advanceHero(idx));
      dotsHost.appendChild(d);
    });
  }

  function renderSafetySummary() {
    const dot = document.getElementById("safety-dot");
    const headline = document.getElementById("safety-headline");
    const sub = document.getElementById("safety-sub");
    const btn = document.getElementById("btn-safety-action");
    if (!dot || !headline || !sub || !btn) return;
    const needsAttention = allGames.filter((g) => Boolean(g.latestHealthWarning));
    const backed = allGames.filter((g) => (g.snapshotCount || 0) > 0);
    if (needsAttention.length > 0) {
      dot.className = "safety-dot warn";
      headline.textContent = `${needsAttention.length} ${needsAttention.length === 1 ? "game needs" : "games need"} you`;
      sub.textContent = `${backed.length} backed up · Your last healthy saves are still safe`;
      btn.textContent = "Fix now";
      btn.classList.remove("hidden");
      btn.onclick = () => openDrawer(needsAttention[0]);
    } else if (backed.length > 0) {
      dot.className = "safety-dot ok";
      headline.textContent = `All ${backed.length} ${backed.length === 1 ? "game" : "games"} protected`;
      sub.textContent = `${allGames.length} total in library · Every latest backup passed health checks`;
      btn.classList.add("hidden");
    } else {
      dot.className = "safety-dot ok";
      headline.textContent = `${allGames.length} ${allGames.length === 1 ? "game" : "games"} ready for backup #1`;
      sub.textContent = "Click Snapshot Now on any game to protect your saves";
      btn.classList.add("hidden");
    }
  }

  function renderHome() {
    if (!allGames.length) return;
    renderSafetySummary();
    renderHeroOnly();
    const pool = featuredPool();

    const qHost = document.getElementById("quick-stack");
    qHost.replaceChildren();
    const qGames = pool.slice(1, 4).length >= 3 ? pool.slice(1, 4) : allGames.slice(0, 3);
    qGames.forEach((g) => {
      const btn = document.createElement("button");
      btn.type = "button"; btn.className = "quick-item";
      btn.dataset.gameId = g.gameId;
      btn.dataset.imgClass = "slotone-img";
      const th = document.createElement("div");
      th.className = "quick-thumb img-slot"; th.style.background = posterGradient(g);
      const fb = document.createElement("span"); fb.textContent = monogram(g.gameName);
      th.appendChild(fb);
      if (g.coverUrl) {
        const im = document.createElement("img");
        im.className = "slotone-img"; im.src = g.coverUrl; im.alt = ""; im.onerror = () => im.remove();
        th.appendChild(im);
      }
      const meta = document.createElement("div"); meta.className = "quick-meta";
      meta.append(
        el("div", "quick-title patch-title", g.gameName),
        el("div", "quick-sub", `${g.sourceApp || g.sourceKind} · ${g.totalFormatted}${g.canPlay ? " · Playable" : ""}`),
      );
      const chev = document.createElement("span"); chev.className = "quick-chev"; chev.textContent = "›";
      btn.append(th, meta, chev);
      btn.addEventListener("click", () => openDrawer(g));
      qHost.appendChild(btn);
    });

    const sHost = document.getElementById("showcase-row");
    sHost.replaceChildren();
    const showPool = pool.length >= 6 ? pool : allGames;
    for (let i = 0; i < Math.min(3, showPool.length); i++) {
      const g = showPool[(showcaseOffset + i) % showPool.length];
      const card = document.createElement("div");
      card.className = "show-card"; card.tabIndex = 0;
      card.dataset.gameId = g.gameId;
      card.appendChild(buildCoverEl(g));
      const shade = document.createElement("div"); shade.className = "card-shade"; card.appendChild(shade);

      const top = document.createElement("div"); top.className = "show-card-top";
      const play = document.createElement("button");
      play.type = "button"; play.className = "show-play";
      play.title = g.canPlay ? "Play Game" : "Snapshot Now";
      play.appendChild(createPlayIconSvg());
      play.addEventListener("click", (e) => { e.stopPropagation(); g.canPlay ? launchGame(g) : takeSnapshot(g); });
      const bdg = document.createElement("span");
      if (g.latestHealthWarning) {
        bdg.className = "show-badge warn";
        bdg.textContent = "!";
        bdg.title = formatBackupWarningForPlayer(g.latestHealthWarning);
      } else {
        bdg.className = "show-badge" + (g.snapshotCount > 0 ? " ok" : "");
        bdg.textContent = g.snapshotCount > 0 ? "✓" : (PLAT_META[g.sourceKind]?.short || "?");
      }
      top.append(play, bdg); card.appendChild(top);

      const info = document.createElement("div"); info.className = "show-info";
      const t = document.createElement("div"); t.className = "show-title patch-title"; t.textContent = g.gameName;
      const sub = document.createElement("div"); sub.className = "show-sub";
      sub.textContent = `${g.totalFormatted} · ${relativeTime(g.lastModifiedUnix)}`;
      info.append(t, sub); card.appendChild(info);
      card.addEventListener("click", () => openDrawer(g));
      sHost.appendChild(card);
    }

    const snap = recentSnapshots[0];
    const actIcon = document.getElementById("act-icon"); actIcon.replaceChildren();
    const actBadge = document.getElementById("act-badge");
    actBadge.classList.remove("act-badge-warn");
    const target = snap ? allGames.find((x) => x.gameId === snap.gameId) : allGames[0];
    if (snap) {
      const snapWarn = snapshotHealthWarning(snap);
      document.getElementById("activity-heading").textContent = snapWarn ? "Backup Needs a Check" : "Latest Backup";
      document.getElementById("act-title").textContent = snap.gameName;
      actBadge.textContent = `${snap.sourceApp || snap.sourceKind} · ${snapWarn ? shortWarningChipLabel(snapWarn, snap) : (snap.pinned ? "Pinned" : "Saved")}`;
      if (snapWarn) actBadge.classList.add("act-badge-warn");
      document.getElementById("act-time").textContent = snap.createdUtc.slice(0, 16).replace("T", " ");
      document.getElementById("act-sub").textContent = snapWarn
        ? formatBackupWarningForPlayer(snapWarn, snap)
        : `${pluralFiles(snap.fileCount)} · ${snap.totalFormatted}`;
    } else if (target) {
      document.getElementById("activity-heading").textContent = "Ready to Protect";
      document.getElementById("act-title").textContent = target.gameName;
      document.getElementById("act-badge").textContent = target.sourceApp || target.sourceKind;
      document.getElementById("act-time").textContent = relativeTime(target.lastModifiedUnix);
      document.getElementById("act-sub").textContent = `${pluralFiles(target.fileCount)} · ${target.totalFormatted}`;
    }
    if (target?.coverUrl) {
      const im = document.createElement("img"); im.src = target.coverUrl; im.alt = ""; im.onerror = () => im.remove();
      actIcon.appendChild(im);
    } else if (target) actIcon.textContent = monogram(target.gameName);
    document.getElementById("act-btn-snap").onclick = () => target && (target.canPlay ? launchGame(target) : takeSnapshot(target));
    document.getElementById("act-btn-open").onclick = () => target && openDrawer(target);

    const totalBytes = allGames.reduce((acc, g) => acc + (g.totalBytes || 0), 0);
    document.getElementById("stat-total-size").textContent = formatBytes(totalBytes);
    document.getElementById("stat-total-games").textContent = `${allGames.length} saves`;

    const counts = {};
    for (const g of allGames) counts[g.sourceKind] = (counts[g.sourceKind] || 0) + 1;
    const top3 = Object.entries(counts).sort((a, b) => b[1] - a[1]).slice(0, 3);
    const scHost = document.getElementById("stat-circles"); scHost.replaceChildren();
    const orbGrads = [
      "linear-gradient(145deg,#ff7f76,#c93e4e)",
      "linear-gradient(145deg,#fce3cf,#c98873)",
      "linear-gradient(145deg,#8b6ff7,#4e42c6)",
    ];
    top3.forEach(([kind, cnt], idx) => {
      const m = PLAT_META[kind] || { label: kind, short: kind.slice(0, 3).toUpperCase() };
      const btn = document.createElement("button"); btn.type = "button"; btn.className = "stat-circle-item";
      const orb = el("div", "stat-orb", m.short);
      orb.style.background = orbGrads[idx];
      if (idx === 1) orb.style.color = "#2b0f14";
      btn.append(orb, el("span", "stat-orb-label", String(cnt)), el("span", "stat-orb-sub", m.label));
      btn.addEventListener("click", () => { activePlatform = kind; switchView("library"); });
      scHost.appendChild(btn);
    });
  }

  function renderRightRail() {
    const qaHost = document.getElementById("quick-avatars"); qaHost.replaceChildren();
    allGames.slice(0, 6).forEach((g) => {
      const btn = document.createElement("button");
      btn.type = "button"; btn.className = "avatar-btn";
      btn.dataset.gameId = g.gameId;
      btn.dataset.imgClass = "slotone-img";
      btn.title = g.latestHealthWarning
        ? `${g.gameName} (${g.sourceApp || g.sourceKind}) — ${shortWarningChipLabel(g.latestHealthWarning)}`
        : `${g.gameName} (${g.sourceApp || g.sourceKind})`;
      const inner = document.createElement("div"); inner.className = "av-inner img-slot";
      inner.style.background = posterGradient(g);
      const fb = document.createElement("span"); fb.textContent = monogram(g.gameName); inner.appendChild(fb);
      if (g.coverUrl) {
        const im = document.createElement("img");
        im.className = "slotone-img"; im.src = g.coverUrl; im.alt = g.gameName; im.onerror = () => im.remove();
        inner.appendChild(im);
      }
      const dot = document.createElement("span"); dot.className = "av-dot";
      if (g.latestHealthWarning) {
        dot.classList.add("av-dot-warn");
      } else {
        dot.style.background = g.snapshotCount > 0 ? "var(--ok)" : "var(--coral-bright)";
      }
      btn.append(inner, dot);
      btn.addEventListener("click", () => openDrawer(g));
      qaHost.appendChild(btn);
    });

    const qpHost = document.getElementById("quick-platforms"); qpHost.replaceChildren();
    ["steam", "switch", "wiiu", "ps2"].forEach((k) => {
      if (!allGames.some((g) => g.sourceKind === k)) return;
      const m = PLAT_META[k];
      const b = document.createElement("button"); b.type = "button"; b.className = "plat-mini-btn";
      b.title = `Filter: ${m.label}`; b.textContent = m.short;
      b.style.boxShadow = `inset 0 0 0 1px ${m.color}55`;
      b.addEventListener("click", () => { activePlatform = k; switchView("library"); });
      qpHost.appendChild(b);
    });
  }

  function renderPlatformChips() {
    const host = document.getElementById("platform-chips");
    const counts = {
      all: allGames.length,
      __fav: allGames.filter((g) => g.favorite).length,
      __playable: allGames.filter((g) => g.canPlay).length,
    };
    for (const g of allGames) counts[g.sourceKind] = (counts[g.sourceKind] || 0) + 1;
    const keys = [
      "all",
      ...(counts.__fav > 0 ? ["__fav"] : []),
      ...(counts.__playable > 0 ? ["__playable"] : []),
      ...Object.keys(counts)
        .filter((k) => k !== "all" && k !== "__fav" && k !== "__playable")
        .sort((a, b) => counts[b] - counts[a]),
    ];
    host.replaceChildren();
    for (const k of keys) {
      const m = k === "__fav"
        ? { label: "★ Favorites", color: "#fbbf24" }
        : k === "__playable"
          ? { label: "Playable", color: "#34d399" }
          : (PLAT_META[k] || { label: k, color: "#94a3b8" });
      const btn = document.createElement("button");
      btn.type = "button"; btn.role = "tab";
      btn.className = "plat-chip" + (activePlatform === k ? " active" : "");
      const dot = el("span", "p-dot"); dot.style.background = m.color;
      const cntEl = el("span", null, String(counts[k] || 0)); cntEl.style.opacity = ".7";
      btn.append(dot, el("span", null, m.label), cntEl);
      btn.addEventListener("click", () => { activePlatform = k; renderPlatformChips(); renderLibrary(); });
      host.appendChild(btn);
    }
  }

  function filteredGames() {
    const q = document.getElementById("search-input").value.trim().toLowerCase();
    const list = allGames.filter((g) => {
      if (activeView === "backed" && !g.snapshotCount) return false;
      if (activePlatform === "__fav") {
        if (!g.favorite) return false;
      } else if (activePlatform === "__playable") {
        if (!g.canPlay) return false;
      } else if (activePlatform !== "all" && g.sourceKind !== activePlatform) return false;
      if (!q) return true;
      return g.gameName.toLowerCase().includes(q) || (g.sourceApp || "").toLowerCase().includes(q) || (g.externalId || "").toLowerCase().includes(q) || g.path.toLowerCase().includes(q);
    });
    list.sort((a, b) => {
      if (sortMode === "name") return a.gameName.localeCompare(b.gameName);
      if (sortMode === "size") return (b.totalBytes || 0) - (a.totalBytes || 0);
      if (sortMode === "snaps") return (b.snapshotCount || 0) - (a.snapshotCount || 0) || a.gameName.localeCompare(b.gameName);
      if (sortMode === "playable") return Number(b.canPlay) - Number(a.canPlay) || (b.lastModifiedUnix || 0) - (a.lastModifiedUnix || 0);
      return (b.lastModifiedUnix || 0) - (a.lastModifiedUnix || 0) || a.gameName.localeCompare(b.gameName);
    });
    return list;
  }

  function renderMemoryCardsStrip() {
    const strip = document.getElementById("memcards-strip");
    const show = (activeView === "library" || activeView === "backed") && activePlatform === "ps2" && memoryCards.length > 0;
    strip.classList.toggle("hidden", !show);
    if (!show) return;
    strip.replaceChildren();
    memoryCards.forEach((mc) => {
      const tile = document.createElement("div"); tile.className = "memcard-tile";
      const info = el("div", "memcard-info");
      info.append(
        el("div", "memcard-name", mc.gameName),
        el(
          "div",
          "memcard-sub",
          `PS2 Memory Card · ${mc.totalFormatted} · ${mc.snapshotCount} backup(s)${mc.latestHealthWarning ? ` · ${shortWarningChipLabel(mc.latestHealthWarning)}` : ""}`,
        ),
      );
      const btn = document.createElement("button"); btn.type = "button"; btn.className = "btn-glass-sm"; btn.style.padding = "5px 11px"; btn.textContent = "Snapshot";
      btn.addEventListener("click", () => takeSnapshot({ gameId: mc.gameId, gameName: mc.gameName, sourceKind: mc.sourceKind, path: mc.path }));
      tile.append(el("div", "memcard-badge", "MC"), info, btn);
      strip.appendChild(tile);
    });
  }

  let renderLibSeq = 0;

  function buildLibraryItemNode(g) {
    if (viewMode === "grid") {
      const card = document.createElement("div");
      card.className = "game-card"; card.role = "listitem"; card.tabIndex = 0;
      card.dataset.gameId = g.gameId;
      card.appendChild(buildCoverEl(g));
      const shade = document.createElement("div"); shade.className = "card-shade"; card.appendChild(shade);

      const top = document.createElement("div"); top.className = "card-top";
      const pChip = document.createElement("span"); pChip.className = "chip";
      pChip.textContent = (PLAT_META[g.sourceKind] || { label: g.sourceKind }).label;
      top.appendChild(pChip);
      if (g.latestHealthWarning) {
        const wChip = el("span", "chip chip-warn", shortWarningChipLabel(g.latestHealthWarning));
        wChip.title = formatBackupWarningForPlayer(g.latestHealthWarning);
        top.appendChild(wChip);
      } else if (g.favorite) {
        const fc = document.createElement("span"); fc.className = "chip chip-fav"; fc.textContent = "★";
        top.appendChild(fc);
      } else if (g.canPlay) {
        const playB = document.createElement("button");
        playB.type = "button"; playB.className = "chip-play"; playB.textContent = "▶ Play";
        playB.addEventListener("click", (e) => { e.stopPropagation(); launchGame(g); });
        top.appendChild(playB);
      } else if (g.snapshotCount > 0) {
        const sChip = document.createElement("span"); sChip.className = "chip chip-ok";
        sChip.textContent = `${g.snapshotCount} ✓`; top.appendChild(sChip);
      }
      card.appendChild(top);

      const info = document.createElement("div"); info.className = "card-info";
      const t = document.createElement("div"); t.className = "card-title patch-title"; t.textContent = g.gameName;
      const m = document.createElement("div"); m.className = "card-meta";
      m.append(el("span", null, g.totalFormatted), el("span", null, relativeTime(g.lastModifiedUnix)));
      info.append(t, m);
      if (Array.isArray(g.recentBlocks) && g.recentBlocks.length) {
        const blocksHost = el("div", "mc-blocks");
        renderMemoryBlocks(blocksHost, g.recentBlocks);
        info.appendChild(blocksHost);
      }
      card.appendChild(info);
      card.addEventListener("click", () => openDrawer(g));
      card.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); openDrawer(g); } });
      return card;
    }

    const row = document.createElement("div");
    row.className = "list-row"; row.role = "listitem"; row.tabIndex = 0;
    row.dataset.gameId = g.gameId;
    row.dataset.imgClass = "slotone-img";
    const thumb = document.createElement("div"); thumb.className = "list-thumb img-slot"; thumb.style.background = posterGradient(g);
    const fb = document.createElement("span"); fb.textContent = monogram(g.gameName); thumb.appendChild(fb);
    if (g.coverUrl) {
      const im = document.createElement("img"); im.className = "slotone-img"; im.src = g.coverUrl; im.alt = ""; im.onerror = () => im.remove();
      thumb.appendChild(im);
    }
    const nameCol = document.createElement("div");
    nameCol.append(
      el("div", "list-name patch-title", g.gameName),
      el("div", "list-sub", g.path),
    );
    const src = document.createElement("div"); src.className = "list-cell"; src.textContent = g.sourceApp || g.sourceKind;
    const sz = document.createElement("div"); sz.className = "list-cell"; sz.textContent = g.totalFormatted;
    const fl = document.createElement("div"); fl.className = "list-cell"; fl.textContent = pluralFiles(g.fileCount);
    const md = document.createElement("div"); md.className = "list-cell"; md.textContent = relativeTime(g.lastModifiedUnix);

    const acts = document.createElement("div"); acts.className = "list-actions";
    if (g.latestHealthWarning) {
      const wc = el("span", "chip chip-warn", shortWarningChipLabel(g.latestHealthWarning));
      wc.title = formatBackupWarningForPlayer(g.latestHealthWarning);
      acts.appendChild(wc);
    }
    if (g.favorite) {
      const fc = document.createElement("span"); fc.className = "chip chip-fav"; fc.textContent = "★";
      acts.appendChild(fc);
    }
    if (g.canPlay) {
      const pb = document.createElement("button"); pb.type = "button"; pb.className = "btn-coral"; pb.style.padding = "6px 11px"; pb.textContent = "▶";
      pb.title = "Play Game"; pb.addEventListener("click", (e) => { e.stopPropagation(); launchGame(g); }); acts.appendChild(pb);
    }
    const sb = document.createElement("button"); sb.type = "button"; sb.className = "btn-glass-sm"; sb.style.padding = "6px 11px"; sb.textContent = "Snapshot";
    sb.addEventListener("click", (e) => { e.stopPropagation(); takeSnapshot(g); }); acts.appendChild(sb);
    row.append(thumb, nameCol, src, sz, fl, md, acts);
    row.addEventListener("click", () => openDrawer(g));
    row.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); openDrawer(g); } });
    return row;
  }

  function renderLibrary() {
    renderMemoryCardsStrip();
    const meta = activePlatform === "__fav"
      ? { label: "Favorites" }
      : activePlatform === "__playable"
        ? { label: "Playable" }
        : (PLAT_META[activePlatform] || { label: activePlatform });
    document.getElementById("library-heading").textContent = activeView === "backed" ? `Backups · ${meta.label}` : meta.label;
    const list = filteredGames();
    const bytes = list.reduce((a, g) => a + (g.totalBytes || 0), 0);
    document.getElementById("library-sub").textContent = `${list.length} save folder(s) · ${formatBytes(bytes)} total`;

    const host = document.getElementById("games-container");
    host.className = viewMode === "grid" ? "games-grid" : "games-list";
    host.replaceChildren();
    if (!list.length) {
      const p = el("p", "empty");
      p.append(
        document.createTextNode("No saves matched your filter. Try clearing search or clicking "),
        el("strong", null, "+ Add Save"),
        document.createTextNode("."),
      );
      host.appendChild(p);
      return;
    }

    const seq = ++renderLibSeq;
    const batchSize = 48;
    let cursor = 0;
    const appendBatch = () => {
      if (seq !== renderLibSeq) return;
      const frag = document.createDocumentFragment();
      const end = Math.min(list.length, cursor + batchSize);
      for (; cursor < end; cursor++) {
        frag.appendChild(buildLibraryItemNode(list[cursor]));
      }
      host.appendChild(frag);
      if (cursor < list.length) {
        requestAnimationFrame(appendBatch);
      }
    };
    appendBatch();
  }

  // Arrow-key navigation across Library grid & list items
  document.getElementById("games-container").addEventListener("keydown", (e) => {
    if (!["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) return;
    const host = document.getElementById("games-container");
    const items = Array.from(host.children);
    const idx = items.indexOf(document.activeElement);
    if (idx < 0) return;
    e.preventDefault();
    let cols = 1;
    if (viewMode === "grid" && items.length > 1) {
      const top0 = items[0].getBoundingClientRect().top;
      cols = items.findIndex((it) => Math.abs(it.getBoundingClientRect().top - top0) > 4);
      if (cols <= 0) cols = items.length;
    }
    const delta = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? -1 : e.key === "ArrowDown" ? cols : -cols;
    const next = Math.max(0, Math.min(items.length - 1, idx + delta));
    if (items[next]) items[next].focus();
  });

  function syncDrawerHero(g) {
    const poster = document.getElementById("drawer-poster"); poster.replaceChildren();
    poster.style.background = posterGradient(g);
    if (g.coverUrl) {
      const im = document.createElement("img"); im.src = g.coverUrl; im.alt = g.gameName;
      im.onerror = () => { poster.textContent = monogram(g.gameName); };
      poster.appendChild(im);
    } else poster.textContent = monogram(g.gameName);
    const hSrc = safeArtCssUrl(bestHeroSrc(g));
    document.getElementById("drawer-hero-bg").style.backgroundImage = hSrc ? `url("${hSrc}")` : posterGradient(g);
  }

  function renderStoreMeta(g, store) {
    const descEl = document.getElementById("ov-desc");
    const tagsEl = document.getElementById("ov-tags");
    const linksEl = document.getElementById("ov-links");
    const specsWrap = document.getElementById("ov-specs-wrap");
    const specsEl = document.getElementById("ov-specs");
    const achCount = document.getElementById("dtab-ach-count");
    const achPanel = document.getElementById("dtab-panel-achievements");

    tagsEl.replaceChildren();
    linksEl.replaceChildren();

    if (store) {
      descEl.textContent = store.short_description || `${g.gameName} (${g.sourceApp || g.sourceKind}).`;
      [store.developer, store.release_date, ...(store.genres || [])].filter(Boolean).slice(0, 6).forEach((tag) => {
        const sp = document.createElement("span"); sp.className = "chip"; sp.textContent = tag;
        tagsEl.appendChild(sp);
      });
      const linkDefs = [
        ["Store Page", store.store_url],
        ["Community Guides", store.guides_url],
        ["PCGamingWiki", store.wiki_url],
      ];
      linkDefs.forEach(([label, url]) => {
        if (!url) return;
        const b = document.createElement("button"); b.type = "button"; b.className = "btn-glass-sm"; b.textContent = `${label} ↗`;
        b.addEventListener("click", () => ipc("open_url", { url }).catch((e) => showToast(e.message)));
        linksEl.appendChild(b);
      });
      if (store.min_requirements) {
        specsWrap.classList.remove("hidden");
        specsEl.textContent = store.min_requirements;
      } else specsWrap.classList.add("hidden");

      const totalAch = store.total_achievements || 0;
      achCount.textContent = totalAch ? String(totalAch) : "—";
      if (totalAch && store.achievements && store.achievements.length) {
        const hdr = el("p", "muted", `${totalAch} achievements listed on Steam (showing highlights):`);
        hdr.style.marginBottom = "6px";
        achPanel.replaceChildren(hdr);
        store.achievements.forEach((a) => {
          const row = document.createElement("div"); row.className = "ach-row";
          row.append(
            el("span", `ach-dot ${a.unlocked ? "on" : ""}`.trim()),
            el("span", null, a.name),
          );
          achPanel.appendChild(row);
        });
      } else {
        achPanel.replaceChildren(el("p", "empty", totalAch ? `${totalAch} Steam achievements available.` : "No achievement data found for this title."));
      }
    } else {
      descEl.textContent = g.note || `${g.gameName} (${g.sourceApp || g.sourceKind}) — ready for snapshots and launching.`;
      specsWrap.classList.add("hidden");
      achCount.textContent = "—";
      achPanel.replaceChildren(el("p", "empty", "Link a Steam AppID or launch via Steam to load achievement metadata."));
    }

    // "More in Your Library" — local franchise recommendations!
    const relWrap = document.getElementById("ov-related-wrap");
    const relHost = document.getElementById("ov-related");
    const fk = g.franchiseKey;
    const related = allGames.filter((x) => {
      if (x.gameId === g.gameId) return false;
      if (fk && x.franchiseKey === fk) return true;
      return false;
    }).slice(0, 6);
    if (related.length) {
      relWrap.classList.remove("hidden");
      relHost.replaceChildren();
      related.forEach((r) => {
        const c = document.createElement("div"); c.className = "rel-card";
        c.style.background = posterGradient(r);
        if (r.coverUrl) {
          const im = document.createElement("img"); im.src = r.coverUrl; im.alt = r.gameName; im.onerror = () => im.remove();
          c.appendChild(im);
        }
        const sh = document.createElement("div"); sh.className = "rel-shade";
        const sp = document.createElement("span"); sp.textContent = r.gameName;
        c.append(sh, sp);
        c.addEventListener("click", () => openDrawer(r));
        relHost.appendChild(c);
      });
    } else {
      relWrap.classList.add("hidden");
    }
  }

  async function openDrawer(g) {
    selectedGame = g;
    document.getElementById("drawer-backdrop").classList.remove("hidden");
    document.getElementById("detail-drawer").classList.remove("hidden");
    document.getElementById("drawer-title").textContent = g.gameName;
    document.getElementById("drawer-platform").textContent = g.sourceApp || g.sourceKind;
    const pt = document.getElementById("drawer-playtime");
    if (g.playtime) { pt.textContent = `Played ${formatPlaytime(g.playtime)}`; pt.classList.remove("hidden"); }
    else pt.classList.add("hidden");
    document.getElementById("drawer-cloud-badge").classList.toggle("hidden", g.sourceKind === "steam");
    refreshCloudShield(g);

    document.getElementById("btn-drawer-play").classList.toggle("hidden", !g.canPlay);
    syncHealthyRestoreButtons(g);
    document.getElementById("btn-drawer-fav").textContent = g.favorite ? "★ Favorited" : "☆ Favorite";
    document.getElementById("btn-drawer-snapshot").classList.toggle("hidden", g.hasSave === false);
    document.getElementById("btn-drawer-link-exe").textContent = g.canPlay ? "Change .exe" : "Link .exe";
    const exeBox = document.getElementById("meta-exe-box");
    if (g.launchPath) { exeBox.classList.remove("hidden"); document.getElementById("meta-exe").textContent = `${g.launchLabel || "EXE"}: ${g.launchPath}`; }
    else exeBox.classList.add("hidden");

    const roots = g.saveRoots || [];
    const rootsBox = document.getElementById("meta-roots-box");
    const rootsList = document.getElementById("meta-roots-list");
    if (roots.length > 1) {
      rootsBox.classList.remove("hidden");
      rootsList.replaceChildren();
      roots.forEach((r) => {
        const row = document.createElement("div"); row.className = "root-row";
        const meta = el("div", "root-meta");
        meta.append(
          el("strong", null, r.sourceApp),
          document.createTextNode(` · ${r.totalFormatted} (${pluralFiles(r.fileCount)})`),
          el("code", null, r.path),
        );
        if (r.latestHealthWarning) {
          meta.appendChild(el("div", "root-warn", formatBackupWarningForPlayer(r.latestHealthWarning)));
        }
        const btns = el("div", "root-btns");
        const sb = document.createElement("button"); sb.type = "button"; sb.className = "btn-coral"; sb.style.padding = "4px 9px"; sb.style.fontSize = "10.5px"; sb.textContent = "Snap";
        sb.addEventListener("click", () => takeSnapshot({ gameId: r.gameId, gameName: g.gameName, sourceKind: r.sourceKind, path: r.path }));
        const ob = document.createElement("button"); ob.type = "button"; ob.className = "btn-glass-sm"; ob.style.padding = "4px 9px"; ob.style.fontSize = "10.5px"; ob.textContent = "Open";
        ob.addEventListener("click", () => ipc("open_folder", { path: r.path }).catch(() => {}));
        btns.append(sb, ob);
        row.append(meta, btns);
        rootsList.appendChild(row);
      });
    } else {
      rootsBox.classList.add("hidden");
    }

    syncDrawerHero(g);
    syncLiveTimer(g);
    syncDrawerHealthBanner(g);
    document.getElementById("meta-played").textContent = g.totalPlayedSeconds ? formatDuration(g.totalPlayedSeconds) : (g.playtime ? formatPlaytime(g.playtime) : "—");
    document.getElementById("meta-last-played").textContent = g.lastPlayedUnix ? relativeTime(g.lastPlayedUnix) : "Never";
    document.getElementById("meta-disk-ver").textContent = g.hasSave === false ? "Scanning…" : `${g.totalFormatted}`;
    document.getElementById("meta-mtime").textContent = g.lastModifiedUtc ? g.lastModifiedUtc.slice(0, 10) : "—";
    document.getElementById("meta-path-label").textContent = g.hasSave === false ? "INSTALL FOLDER" : "PRIMARY SAVE PATH";
    document.getElementById("meta-path").textContent = g.path;
    const isGta = /grand theft auto|gta\s*v|\bgta\b/i.test(g.gameName || "");
    document.getElementById("btn-comm-gta5").classList.toggle("hidden", !isGta);

    renderStoreMeta(g, null);
    loadedCommunityGameId = null;
    document.getElementById("comm-status").textContent = "Click Refresh or open this tab to browse community saves.";
    document.getElementById("comm-list").replaceChildren();
    const activeDtab = document.querySelector(".dtab.active");
    if (activeDtab && activeDtab.dataset.dtab === "community") loadCommunitySavesForGame(g, true);
    await Promise.all([loadHistory(g), loadSaveFiles(g), loadGameDetails(g)]);
  }

  async function loadGameDetails(g) {
    try {
      const d = await ipc("game_details", {
        gameId: g.gameId,
        gameName: g.gameName,
        externalId: g.externalId,
        path: g.path,
      });
      if (!selectedGame || selectedGame.gameId !== g.gameId) return;
      const parts = [d.diskSize, d.version ? `v${d.version}` : null].filter(Boolean);
      if (parts.length) document.getElementById("meta-disk-ver").textContent = parts.join(" · ");
      if (d.installedUtc) document.getElementById("meta-mtime").textContent = d.installedUtc.slice(0, 10);
      if (d.telemetry) {
        g.favorite = d.telemetry.favorite;
        g.totalPlayedSeconds = d.telemetry.totalSeconds;
        g.activeSinceUnix = d.telemetry.activeSinceUnix;
        document.getElementById("btn-drawer-fav").textContent = g.favorite ? "★ Favorited" : "☆ Favorite";
        if (d.telemetry.totalSeconds > 0) document.getElementById("meta-played").textContent = formatDuration(d.telemetry.totalSeconds);
        if (d.telemetry.lastPlayedUtc) document.getElementById("meta-last-played").textContent = d.telemetry.lastPlayedUtc.slice(0, 16).replace("T", " ");
        syncLiveTimer(g);
        const sess = d.telemetry.sessions || [];
        document.getElementById("dtab-sess-count").textContent = String(sess.length);
        const sp = document.getElementById("dtab-panel-sessions");
        if (!sess.length) {
          const emptyP = el("p", "empty");
          emptyP.append(
            document.createTextNode("No play sessions logged yet. Launch this game with "),
            el("strong", null, "▶ Play"),
            document.createTextNode(" or "),
            el("strong", null, "▶ Load & Play"),
            document.createTextNode(" to track session duration."),
          );
          sp.replaceChildren(emptyP);
        } else {
          sp.replaceChildren();
          sess.forEach((s) => {
            const row = document.createElement("div"); row.className = "file-row";
            row.append(
              el("span", "file-name", `${s.startedUtc.slice(0, 16).replace("T", " ")} UTC`),
              el("span", "file-meta", formatDuration(s.durationSeconds)),
            );
            sp.appendChild(row);
          });
        }
      }
      if (d.franchiseKey) g.franchiseKey = d.franchiseKey;
      renderStoreMeta(g, d.store || null);
    } catch (_) {}
  }

  function closeDrawer() {
    clearInterval(liveTimerInterval);
    document.getElementById("drawer-backdrop").classList.add("hidden");
    document.getElementById("detail-drawer").classList.add("hidden");
  }

  async function launchGame(g) {
    try {
      await ipc("launch_game", {
        gameId: g.gameId,
        gameName: g.gameName,
        sourceKind: g.sourceKind,
        savePath: g.hasSave !== false ? g.path : null,
      });
      showToast(`Launching ${g.gameName}…`);
    } catch (err) {
      showToast(err.message);
    }
  }

  async function loadHistory(g) {
    const host = document.getElementById("dtab-panel-snapshots");
    try {
      const data = await ipc("history", { gameId: g.gameId });
      const snaps = data.snapshots || [];
      document.getElementById("dtab-snap-count").textContent = String(snaps.length);
      const latestHealthy = snaps.find((s) => !snapshotHealthWarning(s));
      g.lastHealthySnapshotId = latestHealthy ? latestHealthy.id : null;
      g.lastHealthySnapshotUtc = latestHealthy ? latestHealthy.created_utc : null;
      if (selectedGame && selectedGame.gameId === g.gameId) {
        syncHealthyRestoreButtons(g);
        syncDrawerHealthBanner(g, snaps);
      }
      if (!snaps.length) {
        const p = el("p", "empty");
        p.append(
          document.createTextNode("No backups yet. Click "),
          el("strong", null, "Snapshot Now"),
          document.createTextNode(" to save backup #1."),
        );
        host.replaceChildren(p);
        return;
      }
      host.replaceChildren();
      for (const s of snaps) {
        const warn = snapshotHealthWarning(s);
        const card = document.createElement("div");
        card.className = warn ? "snap-card snap-card-warn" : "snap-card";
        const top = el("div", "snap-top");
        const chips = el("div", "snap-chips");
        if (warn) {
          chips.appendChild(el("span", "chip chip-warn", shortWarningChipLabel(warn, s)));
        }
        if (s.branch) {
          chips.appendChild(el("span", "chip", s.branch));
        }
        if (s.pinned) {
          chips.appendChild(el("span", "chip chip-ok", "PINNED"));
        } else if (!warn) {
          chips.appendChild(el("span", "chip", s.tree_hash.slice(0, 8)));
        }
        top.append(
          el("span", "snap-time", s.created_utc.replace("T", " ").replace("Z", " UTC")),
          chips,
        );
        const meta = el("div", "snap-meta", `${pluralFiles(s.file_count)} · ${formatBytes(s.total_bytes)} raw · ${s.device}`);
        card.append(top, meta);
        if (warn) {
          card.appendChild(el("div", "snap-warning", formatBackupWarningForPlayer(warn, s)));
        }
        if (s.note) { const n = document.createElement("div"); n.className = "snap-note"; n.textContent = s.note; card.appendChild(n); }
        const actions = document.createElement("div"); actions.className = "snap-actions";
        if (g.canPlay) {
          const lp = document.createElement("button"); lp.type = "button"; lp.className = "btn-coral btn-compact";
          lp.textContent = "▶ Load & Play";
          lp.title = "Safely backs up current save, goes back to this save, and launches the game";
          lp.addEventListener("click", async () => {
            if (warn) {
              openFlaggedRestoreDialog({ game: g, snap: s, warning: warn, mode: "restore_and_play" });
              return;
            }
            await runRestoreAction(g, s.id, "restore_and_play", false);
          });
          actions.appendChild(lp);
        }
        const rb = document.createElement("button"); rb.type = "button"; rb.className = "btn-glass-sm btn-compact"; rb.textContent = "Go back to this save";
        rb.addEventListener("click", async () => {
          if (warn) {
            openFlaggedRestoreDialog({ game: g, snap: s, warning: warn, mode: "restore" });
            return;
          }
          await runRestoreAction(g, s.id, "restore", false);
        });
        const pb = document.createElement("button"); pb.type = "button"; pb.className = "btn-glass-sm btn-compact";
        pb.textContent = s.pinned ? "Unpin" : "Pin";
        pb.addEventListener("click", async () => { await ipc("pin", { gameId: g.gameId, snapshotId: s.id, pinned: !s.pinned }); await loadHistory(g); });
        actions.append(rb, pb); card.appendChild(actions); host.appendChild(card);
      }
    } catch (err) { host.replaceChildren(el("p", "empty", `Failed to load history: ${err.message}`)); }
  }

  function renderSaveFilesList(files) {
    const host = document.getElementById("dtab-panel-files");
    document.getElementById("dtab-file-count").textContent = String(files.length);
    if (!files.length) { host.replaceChildren(el("p", "empty", "No files found.")); return; }
    host.replaceChildren();
    for (const f of files) {
      const row = document.createElement("div"); row.className = "file-row";
      const nm = document.createElement("span"); nm.className = "file-name"; nm.textContent = f.name;
      const mt = document.createElement("span"); mt.className = "file-meta";
      mt.textContent = `${f.sizeFormatted} · ${f.modifiedUtc ? f.modifiedUtc.slice(0, 10) : "—"}`;
      row.append(nm, mt); host.appendChild(row);
    }
  }

  async function loadSaveFiles(g) {
    const host = document.getElementById("dtab-panel-files");
    const loadingP = el("p", "muted", "Reading folder…");
    loadingP.style.fontSize = "12px";
    host.replaceChildren(loadingP);
    try {
      await ipc("game_files", { gameId: g.gameId, path: g.path });
    } catch (err) { host.replaceChildren(el("p", "empty", `Could not read folder: ${err.message}`)); }
  }

  async function takeSnapshot(g) {
    try {
      const res = await ipc("snapshot", { gameId: g.gameId, gameName: g.gameName, sourceKind: g.sourceKind, path: g.path });
      const warn = res.snapshot && snapshotHealthWarning(res.snapshot);
      if (warn) {
        showToast(`${g.gameName}: ${formatBackupWarningForPlayer(warn, res.snapshot)}`);
      } else {
        showToast(res.created ? `Backed up ${g.gameName}.` : `${g.gameName} has not changed since the last backup.`);
      }
      await scan(false);
      if (selectedGame && selectedGame.gameId === g.gameId) {
        const fresh = allGames.find((x) => x.gameId === g.gameId) || g;
        await openDrawer(fresh);
      }
    } catch (err) { showToast(`Backup failed: ${err.message}`); }
  }

  async function triggerArtworkFetch(force = false) {
    try {
      const res = await ipc("fetch_artwork", { force });
      if (res.started) {
        artFetching = true;
        document.getElementById("art-status-pill").classList.remove("hidden");
        document.getElementById("art-status-text").textContent = `Art 0/${res.total}`;
      } else if (force) {
        showToast("All artwork is already cached.");
      }
    } catch (err) { showToast(`Artwork error: ${err.message}`); }
  }

  async function loadSettings() {
    try {
      const s = await ipc("get_settings");
      document.getElementById("sgdb-key-input").value = s.steamgriddbApiKey || "";
      document.getElementById("nexus-key-input").value = s.nexusApiKey || "";
      document.getElementById("chk-auto-backup").checked = Boolean(s.autoBackupEnabled);
      document.getElementById("chk-minimize-tray").checked = Boolean(s.minimizeToTray);
      document.getElementById("drive-client-id-input").value = s.driveClientId || "";
      document.getElementById("chk-drive-encrypt").checked = Boolean(s.driveEncryptEnabled);
      await refreshDriveStatus();
      const nxmBtn = document.getElementById("btn-toggle-nxm");
      nxmBtn.textContent = s.nxmRegistered ? "Unregister nxm:// Handler" : "Register nxm:// Handler";
      nxmBtn.dataset.registered = s.nxmRegistered ? "1" : "0";
      const nSt = document.getElementById("nexus-status");
      nSt.textContent = s.nxmRegistered
        ? "nxm:// handler is active for your Windows account."
        : "nxm:// handler not registered (you can always drag & drop downloaded files anytime).";
      nSt.classList.remove("hidden");

      const gdList = document.getElementById("game-dirs-list");
      const dirs = s.gameInstallDirs || [];
      if (!dirs.length) {
        gdList.replaceChildren(el("p", "muted", "No extra local folders added yet (Steam & Epic are scanned automatically)."));
      } else {
        gdList.replaceChildren();
        dirs.forEach((d) => {
          const row = document.createElement("div"); row.className = "hidden-row";
          const sp = document.createElement("code"); sp.className = "vault-code"; sp.textContent = d;
          const rb = document.createElement("button"); rb.type = "button"; rb.className = "btn-glass-sm"; rb.textContent = "Remove";
          rb.addEventListener("click", async () => { await ipc("remove_game_dir", { path: d }); await scan(false); await loadSettings(); });
          row.append(sp, rb); gdList.appendChild(row);
        });
      }

      const list = document.getElementById("hidden-list");
      const hidden = s.hiddenGames || [];
      if (!hidden.length) list.replaceChildren(el("p", "muted", "No hidden folders."));
      else {
        list.replaceChildren();
        hidden.forEach((h) => {
          const row = document.createElement("div"); row.className = "hidden-row";
          const lbl = document.createElement("span");
          lbl.append(el("strong", null, h.gameName), el("span", "muted", ` · ${h.sourceApp}`));
          const ub = document.createElement("button"); ub.type = "button"; ub.className = "btn-glass-sm"; ub.textContent = "Unhide";
          ub.addEventListener("click", async () => { await ipc("unhide_game", { gameId: h.gameId }); await scan(false); await loadSettings(); });
          row.append(lbl, ub); list.appendChild(row);
        });
      }
    } catch (err) { showToast(`Settings error: ${err.message}`); }
  }

  function applySidebarCollapsed(collapsed) {
    document.getElementById("app-frame").classList.toggle("collapsed", collapsed);
    document.getElementById("btn-toggle-sidebar").textContent = collapsed ? "»" : "«";
  }

  async function scan(autoFetchArt = true) {
    try {
      const data = await ipc("scan", { source: "all" });
      allGames = data.games || [];
      memoryCards = data.memoryCards || [];
      recentSnapshots = data.recentSnapshots || [];

      const greetEl = document.getElementById("greeting-text");
      greetEl.replaceChildren(
        document.createTextNode(`${greetingPrefix()}, `),
        el("strong", null, data.userName || "Player"),
      );
      document.getElementById("user-avatar").textContent = monogram(data.userName || "S1");
      document.getElementById("rail-count-lib").textContent = String(allGames.length);
      const bk = document.getElementById("rail-count-backed");
      bk.textContent = String(data.backedUpGames || 0);
      bk.classList.toggle("hidden", !(data.backedUpGames > 0));
      document.getElementById("vault-size-summary").textContent = `${data.vaultBytesFormatted || "0 B"} stored across ${data.backedUpGames || 0} game(s)`;
      document.getElementById("vault-path-full").textContent = data.vaultRoot || "—";
      document.getElementById("installed-count-text").replaceChildren(
        document.createTextNode("Detected "),
        el("strong", null, String(data.installedCount || 0)),
        document.createTextNode(" installed Steam/Epic/local games automatically. Add any extra folders containing installed games to scan their "),
        el("code", null, ".exe"),
        document.createTextNode(" and enable "),
        el("strong", null, "Play"),
        document.createTextNode(" / "),
        el("strong", null, "Load & Play"),
        document.createTextNode("."),
      );
      applySidebarCollapsed(Boolean(data.sidebarCollapsed));

      renderRightRail();
      if (activeView === "home") { renderHome(); startHeroTimer(); }
      else if (activeView === "library" || activeView === "backed") { renderPlatformChips(); renderLibrary(); }

      if (autoFetchArt && !artFetching) triggerArtworkFetch(false);
    } catch (err) { showToast(`Scan failed: ${err.message}`); }
  }

  // Event bindings
  document.querySelectorAll(".rail-btn").forEach((b) => b.addEventListener("click", () => switchView(b.dataset.view)));
  document.getElementById("logo-home").addEventListener("click", () => switchView("home"));
  document.getElementById("btn-toggle-sidebar").addEventListener("click", async () => {
    const next = !document.getElementById("app-frame").classList.contains("collapsed");
    applySidebarCollapsed(next);
    await ipc("set_sidebar", { collapsed: next });
  });

  const heroCard = document.getElementById("hero-card");
  heroCard.addEventListener("mouseenter", () => { heroPaused = true; });
  heroCard.addEventListener("mouseleave", () => { heroPaused = false; });
  document.getElementById("hero-prev").addEventListener("click", () => {
    const n = Math.max(1, featuredPool().slice(0, 6).length);
    advanceHero((heroIndex - 1 + n) % n);
  });
  document.getElementById("hero-next").addEventListener("click", () => {
    const n = Math.max(1, featuredPool().slice(0, 6).length);
    advanceHero((heroIndex + 1) % n);
  });

  document.getElementById("btn-see-more").addEventListener("click", () => { activePlatform = "all"; switchView("library"); });
  document.getElementById("btn-stats-library").addEventListener("click", () => { activePlatform = "all"; switchView("library"); });
  document.getElementById("btn-activity-all").addEventListener("click", () => switchView(recentSnapshots.length ? "backed" : "library"));
  document.getElementById("btn-showcase-next").addEventListener("click", () => {
    showcaseOffset = (showcaseOffset + 3) % Math.max(1, allGames.length);
    renderHome();
  });

  document.getElementById("search-input").addEventListener("input", () => {
    const q = document.getElementById("search-input").value.trim();
    if (q && activeView !== "library" && activeView !== "backed") switchView("library");
    else renderLibrary();
  });
  document.getElementById("sort-select").addEventListener("change", (e) => { sortMode = e.target.value; renderLibrary(); });
  document.getElementById("view-grid").addEventListener("click", () => { viewMode = "grid"; document.getElementById("view-grid").classList.add("active"); document.getElementById("view-list").classList.remove("active"); renderLibrary(); });
  document.getElementById("view-list").addEventListener("click", () => { viewMode = "list"; document.getElementById("view-list").classList.add("active"); document.getElementById("view-grid").classList.remove("active"); renderLibrary(); });
  document.getElementById("btn-install-open").addEventListener("click", () => openInstallModal(null, null));
  document.getElementById("btn-install-close").addEventListener("click", () => document.getElementById("install-save-dialog").close());
  document.getElementById("btn-install-cancel").addEventListener("click", () => document.getElementById("install-save-dialog").close());
  document.getElementById("btn-install-pick-file").addEventListener("click", async () => {
    try {
      const p = await ipc("pick_save_source", { mode: "file" });
      if (p.path) openInstallModal(p.path, null);
    } catch (err) { showToast(err.message); }
  });
  document.getElementById("btn-install-pick-folder").addEventListener("click", async () => {
    try {
      const p = await ipc("pick_save_source", { mode: "folder" });
      if (p.path) openInstallModal(p.path, null);
    } catch (err) { showToast(err.message); }
  });
  document.getElementById("install-target-select").addEventListener("change", (e) => {
    updateInstallCandidateDetails(parseInt(e.target.value || "0", 10));
  });
  document.getElementById("btn-install-confirm").addEventListener("click", async () => {
    const idx = parseInt(document.getElementById("install-target-select").value || "0", 10);
    const chosen = installCandidates[idx];
    if (!installSourcePath || !chosen) return;
    document.getElementById("install-busy").classList.remove("hidden");
    document.getElementById("install-busy-label").textContent = "Backing up original save & installing…";
    try {
      await ipc("apply_save_install", {
        sourcePath: installSourcePath,
        gameId: chosen.game_id,
        createSafety: document.getElementById("install-safety-check").checked,
      });
    } catch (err) {
      document.getElementById("install-busy").classList.add("hidden");
      showToast(`Install failed: ${err.message}`);
    }
  });

  document.getElementById("btn-comm-drop").addEventListener("click", async () => {
    try {
      const p = await ipc("pick_save_source", { mode: "file" });
      if (p.path) openInstallModal(p.path, selectedGame && selectedGame.hasSave !== false ? selectedGame.gameId : null);
    } catch (err) { showToast(err.message); }
  });
  document.getElementById("btn-comm-refresh").addEventListener("click", () => selectedGame && loadCommunitySavesForGame(selectedGame, true));
  document.getElementById("btn-comm-search").addEventListener("click", () => {
    if (!selectedGame) return;
    loadCommunitySavesForGame(selectedGame, true, document.getElementById("comm-search-input").value);
  });
  document.getElementById("comm-search-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && selectedGame) {
      loadCommunitySavesForGame(selectedGame, true, e.target.value);
    }
  });
  document.querySelectorAll(".comm-filter").forEach((btn) => {
    btn.addEventListener("click", () => {
      activeCommTag = btn.dataset.tag || "all";
      document.querySelectorAll(".comm-filter").forEach((b) => b.classList.toggle("active", b === btn));
      if (selectedGame && lastCommunityResult) {
        renderCommunitySaves(selectedGame, lastCommunityResult);
      }
    });
  });
  function nexusSearchUrl(gameName) {
    const raw = String(gameName || "").trim();
    const key = raw.toLowerCase().replace(/[^a-z0-9]/g, "");
    const slugs = {
      grandtheftautov: "gta5",
      gtav: "gta5",
      grandtheftautovenhanced: "gta5enhanced",
      gtavenhanced: "gta5enhanced",
      grandtheftautoiv: "gta4",
      gtaiv: "gta4",
      grandtheftautosanandreas: "gtasanandreas",
      bullyscholarshipedition: "bullyscholarshipedition",
      bully: "bullyscholarshipedition",
      lanoire: "lanoire",
      reddeadredemption2: "reddeadredemption2",
      alanwake2: "alanwake2",
      alanwakeii: "alanwake2",
      balatro: "balatro",
      mouthwashing: "mouthwashing",
      cyberpunk2077: "cyberpunk2077",
      silenthill2: "silenthill2",
      eldenring: "eldenring",
      thelastofusparti: "thelastofuspart1",
      thelastofuspart1: "thelastofuspart1",
      thelastofuspartii: "thelastofuspart2",
      thelastofuspart2: "thelastofuspart2",
      godofwar: "godofwar",
      godofwarragnark: "godofwarragnarok",
      godofwarragnarok: "godofwarragnarok",
      deltarune: "deltarune",
      thewitcher3: "witcher3",
      thewitcher3wildhunt: "witcher3",
      falloutnewvegas: "newvegas",
      falloutnv: "newvegas",
      skyrimspecialedition: "skyrimspecialedition",
      kingdomcomedeliverance: "kingdomcomedeliverance",
      horizonzerodawn: "horizonzerodawn",
      stardewvalley: "stardewvalley",
      hollowknight: "hollowknight",
    };
    const slug = slugs[key];
    if (slug) {
      return `https://www.nexusmods.com/${slug}/mods?keyword=save`;
    }
    return `https://www.nexusmods.com/search?q=${encodeURIComponent(raw + " save")}`;
  }

  document.getElementById("btn-comm-nexus").addEventListener("click", () => {
    if (!selectedGame) return;
    ipc("open_url", { url: nexusSearchUrl(selectedGame.gameName) }).catch((e) => showToast(e.message));
  });
  document.getElementById("btn-comm-gb").addEventListener("click", () => {
    if (!selectedGame) return;
    const url = `https://gamebanana.com/search?_sModelName=Mod&_sOrder=best_match&_sSearchString=${encodeURIComponent(selectedGame.gameName + " save")}`;
    ipc("open_url", { url }).catch((e) => showToast(e.message));
  });
  document.getElementById("btn-comm-ia").addEventListener("click", () => {
    if (!selectedGame) return;
    const url = `https://archive.org/search?query=${encodeURIComponent(selectedGame.gameName + " save")}`;
    ipc("open_url", { url }).catch((e) => showToast(e.message));
  });
  document.getElementById("btn-comm-gta5").addEventListener("click", () => {
    const url = "https://www.gta5-mods.com/misc/tags/savegame";
    ipc("open_url", { url }).catch((e) => showToast(e.message));
  });

  document.getElementById("btn-rescue-open").addEventListener("click", () => openRescueModal(false));
  document.querySelectorAll(".js-rescue-export").forEach((b) => b.addEventListener("click", () => { openRescueModal(false); startRescueExport(); }));
  document.querySelectorAll(".js-rescue-import").forEach((b) => b.addEventListener("click", () => openRescueModal(true)));
  document.getElementById("btn-rescue-close").addEventListener("click", () => document.getElementById("rescue-dialog").close());
  document.getElementById("btn-rescue-export").addEventListener("click", startRescueExport);
  document.getElementById("btn-rescue-pick").addEventListener("click", pickAndPreviewRescue);
  document.getElementById("btn-rescue-cancel-preview").addEventListener("click", () => {
    document.getElementById("rescue-preview-box").classList.add("hidden");
    pendingRescueZip = null;
  });
  document.getElementById("btn-rescue-confirm-restore").addEventListener("click", async () => {
    if (!pendingRescueZip) return;
    try {
      await ipc("restore_rescue", { zipPath: pendingRescueZip });
      document.getElementById("rescue-progress-box").classList.remove("hidden");
      document.getElementById("rescue-progress-label").textContent = "Restoring every game save…";
    } catch (err) { showToast(`Restore failed: ${err.message}`); }
  });

  document.getElementById("btn-scan").addEventListener("click", () => scan(true));
  document.getElementById("btn-fetch-art").addEventListener("click", () => triggerArtworkFetch(true));
  document.getElementById("art-status-pill").addEventListener("click", () => switchView("settings"));
  document.getElementById("btn-theme").addEventListener("click", () => {
    document.documentElement.dataset.theme = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
  });

  let pendingFlaggedRestore = null;

  function refreshCloudShield(g) {
    const box = document.getElementById("drawer-cloud-shield");
    const txt = document.getElementById("cloud-shield-text");
    const btn = document.getElementById("btn-cloud-shield-undo");
    if (!box || !txt || !btn || !g) return;
    box.classList.add("hidden");
    ipc("cloud_shield_check", { gameId: g.gameId }).then((res) => {
      if (res && res.changed && res.preLaunchId) {
        txt.textContent = res.summary || "Cloud Shield detected changes since launch.";
        box.classList.remove("hidden");
        btn.onclick = async () => {
          await runRestoreAction(g, res.preLaunchId, "restore", false);
          box.classList.add("hidden");
        };
      }
    }).catch(() => {});
  }

  function syncHealthyRestoreButtons(g) {
    const hasHealthy = Boolean(g && g.lastHealthySnapshotId);
    document.getElementById("btn-drawer-restore-healthy").classList.toggle("hidden", !hasHealthy);
    document.getElementById("btn-drawer-load-healthy").classList.toggle("hidden", !(g && g.canPlay && hasHealthy));
  }

  async function runRestoreAction(g, snapshotId, mode, confirmFlagged) {
    const payload = { gameId: g.gameId };
    if (snapshotId) payload.snapshotId = snapshotId;
    if (confirmFlagged) payload.confirmFlagged = true;
    try {
      const rep = await ipc(mode, payload);
      if (mode === "restore_and_play") {
        showToast(rep.launched ? `Restored ${rep.report.restored_files} file(s) & launching ${g.gameName}!` : `Restored ${rep.report.restored_files} file(s).`);
      } else {
        showToast(`Went back to save (${rep.report.restored_files} file(s); previous save backed up safely).`);
      }
      await loadHistory(g);
    } catch (err) {
      showToast(mode === "restore_and_play" ? `Load & Play failed: ${err.message}` : `Could not go back to save: ${err.message}`);
    }
  }

  function openFlaggedRestoreDialog({ game, snap, warning, mode }) {
    pendingFlaggedRestore = { game, snap, mode };
    const dlg = document.getElementById("flagged-restore-dialog");
    const desc = document.getElementById("flagged-restore-desc");
    const warnEl = document.getElementById("flagged-restore-warn");
    const metaEl = document.getElementById("flagged-restore-meta");
    const useHealthyBtn = document.getElementById("btn-flagged-use-healthy");
    desc.textContent = mode === "restore_and_play"
      ? `You are about to load and launch ${game.gameName} with a flagged backup.`
      : `You are about to go back to a flagged backup for ${game.gameName}.`;
    warnEl.textContent = formatBackupWarningForPlayer(warning, snap);
    metaEl.textContent = `Selected backup: ${snap.created_utc.replace("T", " ").replace("Z", " UTC")} · ${pluralFiles(snap.file_count)} · ${formatBytes(snap.total_bytes)}`;
    useHealthyBtn.classList.toggle("hidden", !game.lastHealthySnapshotId);
    dlg.showModal();
  }

  document.getElementById("btn-flagged-cancel").addEventListener("click", () => {
    pendingFlaggedRestore = null;
    document.getElementById("flagged-restore-dialog").close();
  });
  document.getElementById("btn-flagged-use-healthy").addEventListener("click", async () => {
    const p = pendingFlaggedRestore;
    pendingFlaggedRestore = null;
    document.getElementById("flagged-restore-dialog").close();
    if (p) await runRestoreAction(p.game, null, p.mode, false);
  });
  document.getElementById("btn-flagged-confirm").addEventListener("click", async () => {
    const p = pendingFlaggedRestore;
    pendingFlaggedRestore = null;
    document.getElementById("flagged-restore-dialog").close();
    if (p) await runRestoreAction(p.game, p.snap.id, p.mode, true);
  });

  document.getElementById("btn-drawer-restore-healthy").addEventListener("click", async () => {
    if (!selectedGame) return;
    await runRestoreAction(selectedGame, null, "restore", false);
  });
  document.getElementById("btn-drawer-load-healthy").addEventListener("click", async () => {
    if (!selectedGame) return;
    await runRestoreAction(selectedGame, null, "restore_and_play", false);
  });

  document.getElementById("btn-find-my-save").addEventListener("click", () => {
    document.getElementById("find-save-status").classList.add("hidden");
    document.getElementById("find-save-results").replaceChildren();
    document.getElementById("btn-find-save-diff").disabled = true;
    document.getElementById("find-save-dialog").showModal();
  });
  document.getElementById("btn-find-save-close").addEventListener("click", () => {
    document.getElementById("find-save-dialog").close();
  });
  document.getElementById("btn-find-save-start").addEventListener("click", async () => {
    const st = document.getElementById("find-save-status");
    try {
      const r = await ipc("find_save_start");
      st.textContent = `Baseline captured (${r.baselineFiles} files). Now save your game, then click Check Changes.`;
      st.classList.remove("hidden");
      document.getElementById("btn-find-save-diff").disabled = false;
    } catch (err) {
      st.textContent = `Baseline error: ${err.message}`;
      st.classList.remove("hidden");
    }
  });
  document.getElementById("btn-find-save-diff").addEventListener("click", async () => {
    const st = document.getElementById("find-save-status");
    const list = document.getElementById("find-save-results");
    list.replaceChildren();
    try {
      const r = await ipc("find_save_diff");
      const cands = r.candidates || [];
      if (!cands.length) {
        st.textContent = "No changed save folders detected yet. Make sure you saved in game first.";
        st.classList.remove("hidden");
        return;
      }
      st.textContent = `Found ${cands.length} changed folder(s):`;
      st.classList.remove("hidden");
      for (const c of cands) {
        const row = el("div", "rescue-row");
        const label = el("span", null, `${c.suggestedName} (${c.changedFiles} file(s), ${formatBytes(c.totalBytes)})`);
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "btn-coral btn-compact";
        btn.textContent = "Track Save";
        btn.addEventListener("click", async () => {
          await ipc("add_custom", { name: c.suggestedName, sourceKind: "custom", path: c.folderPath });
          document.getElementById("find-save-dialog").close();
          showToast(`Tracking ${c.suggestedName}!`);
          await scan(false);
        });
        row.append(label, btn);
        list.appendChild(row);
      }
    } catch (err) {
      st.textContent = `Diff error: ${err.message}`;
      st.classList.remove("hidden");
    }
  });

  document.getElementById("btn-close-drawer").addEventListener("click", closeDrawer);
  document.getElementById("drawer-backdrop").addEventListener("click", closeDrawer);
  document.getElementById("btn-drawer-play").addEventListener("click", async () => {
    if (!selectedGame) return;
    try {
      const r = await ipc("launch_game", {
        gameId: selectedGame.gameId,
        gameName: selectedGame.gameName,
        sourceKind: selectedGame.sourceKind,
        savePath: selectedGame.hasSave !== false ? selectedGame.path : null,
      });
      selectedGame.activeSinceUnix = r.startedUnix || Math.floor(Date.now() / 1000);
      syncLiveTimer(selectedGame);
      showToast(`Launching ${selectedGame.gameName} — session timer started.`);
    } catch (err) { showToast(err.message); }
  });
  document.getElementById("btn-drawer-fav").addEventListener("click", async () => {
    if (!selectedGame) return;
    try {
      const r = await ipc("toggle_favorite", { gameId: selectedGame.gameId });
      selectedGame.favorite = r.favorite;
      document.getElementById("btn-drawer-fav").textContent = r.favorite ? "★ Favorited" : "☆ Favorite";
      showToast(r.favorite ? `Added ${selectedGame.gameName} to Favorites.` : `Removed from Favorites.`);
      if (activeView === "library" || activeView === "backed") { renderPlatformChips(); renderLibrary(); }
    } catch (err) { showToast(err.message); }
  });
  document.getElementById("btn-end-session").addEventListener("click", async () => {
    if (!selectedGame) return;
    try {
      const r = await ipc("end_session", { gameId: selectedGame.gameId });
      selectedGame.activeSinceUnix = null;
      syncLiveTimer(selectedGame);
      if (r.recorded) {
        selectedGame.totalPlayedSeconds = r.totalSeconds;
        showToast(`Session logged (${formatDuration(r.session.duration_seconds)}).`);
        await loadGameDetails(selectedGame);
      }
    } catch (err) { showToast(err.message); }
  });
  document.getElementById("btn-drawer-snapshot").addEventListener("click", async () => {
    if (!selectedGame) return;
    const branch = (document.getElementById("drawer-branch-input")?.value || "").trim() || null;
    if (branch) {
      try {
        const r = await ipc("snapshot", {
          gameId: selectedGame.gameId,
          gameName: selectedGame.gameName,
          sourceKind: selectedGame.sourceKind,
          path: selectedGame.path,
          branch,
        });
        showToast(r.created ? `Snapshot saved on branch "${branch}"!` : "Save unchanged.");
        await loadHistory(selectedGame);
      } catch (err) { showToast(`Snapshot failed: ${err.message}`); }
    } else {
      await takeSnapshot(selectedGame);
    }
  });
  document.getElementById("btn-drawer-before-mod").addEventListener("click", async () => {
    if (!selectedGame) return;
    try {
      await ipc("snapshot", {
        gameId: selectedGame.gameId,
        gameName: selectedGame.gameName,
        sourceKind: selectedGame.sourceKind,
        path: selectedGame.path,
        note: "Before-Mod Snapshot",
        branch: "pre-mod",
        pinned: true,
      });
      showToast("Pinned Before-Mod Snapshot saved!");
      await loadHistory(selectedGame);
    } catch (err) { showToast(`Before-Mod snapshot failed: ${err.message}`); }
  });
  document.getElementById("btn-drawer-link-exe").addEventListener("click", async () => {
    if (!selectedGame) return;
    try {
      const picked = await ipc("pick_exe");
      if (!picked.path) return;
      await ipc("link_exe", { gameId: selectedGame.gameId, exePath: picked.path });
      showToast(`Linked executable to ${selectedGame.gameName}!`);
      await scan(false);
      const fresh = allGames.find((x) => x.gameId === selectedGame.gameId);
      if (fresh) await openDrawer(fresh);
    } catch (err) { showToast(`Link failed: ${err.message}`); }
  });
  document.getElementById("btn-drawer-open").addEventListener("click", async () => {
    if (!selectedGame) return;
    try { await ipc("open_folder", { path: selectedGame.path }); }
    catch (err) { showToast(`Open failed: ${err.message}`); }
  });
  document.getElementById("btn-drawer-copy").addEventListener("click", async () => {
    if (!selectedGame) return;
    try { await navigator.clipboard.writeText(selectedGame.path); showToast("Save path copied."); }
    catch (_) { showToast(selectedGame.path); }
  });
  document.getElementById("btn-drawer-hide").addEventListener("click", async () => {
    if (!selectedGame) return;
    const nm = selectedGame.gameName;
    await ipc("hide_game", { gameId: selectedGame.gameId });
    closeDrawer(); showToast(`Hid "${nm}" (restore anytime in Settings).`);
    await scan(false);
  });

  document.querySelectorAll(".dtab").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".dtab").forEach((b) => b.classList.toggle("active", b === btn));
      const t = btn.dataset.dtab;
      ["overview", "snapshots", "community", "sessions", "achievements", "files"].forEach((name) => {
        document.getElementById(`dtab-panel-${name}`).classList.toggle("hidden", t !== name);
      });
      if (t === "community" && selectedGame) loadCommunitySavesForGame(selectedGame, false);
    });
  });

  document.getElementById("btn-snapshot-all").addEventListener("click", async () => {
    const list = filteredGames().filter((g) => g.hasSave !== false);
    let created = 0;
    let flagged = 0;
    for (const g of list) {
      const res = await ipc("snapshot", { gameId: g.gameId, gameName: g.gameName, sourceKind: g.sourceKind, path: g.path });
      if (res.created) created++;
      if (res.snapshot && snapshotHealthWarning(res.snapshot)) flagged++;
    }
    const warnSuffix = flagged > 0 ? ` (${flagged} need a check — empty or smaller than usual)` : "";
    showToast(`Checked ${list.length} game(s); ${created} new backup(s) saved${warnSuffix}.`);
    await scan(false);
  });

  document.getElementById("chk-auto-backup").addEventListener("change", async (e) => {
    try {
      await ipc("save_settings", { autoBackupEnabled: e.target.checked });
      showToast(e.target.checked ? "Automatic backup enabled." : "Automatic backup paused.");
    } catch (err) { showToast(`Settings error: ${err.message}`); }
  });
  document.getElementById("chk-minimize-tray").addEventListener("change", async (e) => {
    try {
      await ipc("save_settings", { minimizeToTray: e.target.checked });
      showToast(e.target.checked ? "Closing window will minimize to tray." : "Closing window will exit SlotOne.");
    } catch (err) { showToast(`Settings error: ${err.message}`); }
  });

  document.getElementById("btn-add-game-dir").addEventListener("click", async () => {
    try {
      const picked = await ipc("pick_folder");
      if (!picked.path) return;
      await ipc("add_game_dir", { path: picked.path });
      showToast(`Added game folder: ${picked.path}`);
      await scan(false);
      await loadSettings();
    } catch (err) { showToast(`Add folder error: ${err.message}`); }
  });

  document.querySelectorAll(".js-rescue-test").forEach((b) => b.addEventListener("click", async () => {
    try {
      const picked = await ipc("pick_rescue_zip");
      if (!picked.path) return;
      showToast("Running isolated test-restore to verify backup…");
      const res = await ipc("rescue_test_restore", { zipPath: picked.path });
      showToast(`Safe to format! Test-restored ${res.restoredFiles} file(s) across ${res.restoredGames} game(s).`);
    } catch (err) {
      showToast(`Test-restore failed — DO NOT FORMAT YET: ${err.message}`);
    }
  }));

  let activeConflict = null;
  async function openConflictCompare(conflict) {
    try {
      const cmp = await ipc("compare_conflict", {
        gameId: conflict.game_id,
        localHeadId: conflict.local_head_id,
        remoteHeadId: conflict.remote_head_id,
      });
      activeConflict = cmp;
      document.getElementById("conflict-compare-summary").textContent =
        `${cmp.gameName}: both snapshots are preserved safely in your vault.`;
      const sides = document.getElementById("conflict-compare-sides");
      sides.replaceChildren(
        el("div", "snap-meta", `Local: ${cmp.local.createdUtc} · ${cmp.local.fileCount} files · ${formatBytes(cmp.local.totalBytes)} · ${cmp.local.device}`),
        el("div", "snap-meta", `Remote: ${cmp.remote.createdUtc} · ${cmp.remote.fileCount} files · ${formatBytes(cmp.remote.totalBytes)} · ${cmp.remote.device}`),
      );
      const files = document.getElementById("conflict-compare-files");
      files.replaceChildren();
      [...(cmp.modified || []).map((f) => `~ ${f}`), ...(cmp.added || []).map((f) => `+ ${f}`), ...(cmp.removed || []).map((f) => `- ${f}`)]
        .slice(0, 25)
        .forEach((line) => files.appendChild(el("div", "snap-meta", line)));
      document.getElementById("conflict-compare-dialog").showModal();
    } catch (err) {
      showToast(`Conflict compare error: ${err.message}`);
    }
  }
  document.getElementById("btn-conflict-keep-both").addEventListener("click", () => {
    document.getElementById("conflict-compare-dialog").close();
    showToast("Both conflict snapshots kept safely in vault.");
  });
  document.getElementById("btn-conflict-use-local").addEventListener("click", async () => {
    if (!activeConflict) return;
    document.getElementById("conflict-compare-dialog").close();
    await ipc("restore", { gameId: activeConflict.gameId, snapshotId: activeConflict.local.id });
    showToast(`Restored Local snapshot for ${activeConflict.gameName}.`);
  });
  document.getElementById("btn-conflict-use-remote").addEventListener("click", async () => {
    if (!activeConflict) return;
    document.getElementById("conflict-compare-dialog").close();
    await ipc("restore", { gameId: activeConflict.gameId, snapshotId: activeConflict.remote.id });
    showToast(`Restored Remote snapshot for ${activeConflict.gameName}.`);
  });

  const savedLang = (() => {
    try { return localStorage.getItem("slotone.lang") || "en"; } catch (_) { return "en"; }
  })();
  const langSelect = document.getElementById("lang-select");
  if (langSelect) {
    langSelect.value = applyLanguage(savedLang);
    langSelect.addEventListener("change", (e) => {
      const chosen = applyLanguage(e.target.value);
      try { localStorage.setItem("slotone.lang", chosen); } catch (_) {}
      showToast(`Language set to ${chosen.toUpperCase()}`);
    });
  }

  let shareCardText = "";
  document.getElementById("btn-drawer-share-card").addEventListener("click", () => {
    if (!selectedGame) return;
    const g = selectedGame;
    const card = document.getElementById("share-card-preview");
    const pt = g.playtime ? formatPlaytime(g.playtime) : "—";
    const status = g.lastHealthySnapshotId ? `Protected (${g.backupCount || 1} backup(s))` : "No backup yet";
    card.replaceChildren(
      el("strong", null, g.gameName),
      el("div", "snap-meta", `Platform: ${g.sourceApp || g.sourceKind} · Playtime: ${pt}`),
      el("div", "snap-meta", `Vault Status: ${status}`),
    );
    shareCardText = `${g.gameName} (${g.sourceApp || g.sourceKind}) — Playtime: ${pt} — ${status} · Backed up with SlotOne`;
    document.getElementById("share-card-dialog").showModal();
  });
  document.getElementById("btn-share-card-close").addEventListener("click", () => {
    document.getElementById("share-card-dialog").close();
  });
  document.getElementById("btn-share-card-copy").addEventListener("click", async () => {
    try {
      if (navigator.clipboard && shareCardText) {
        await navigator.clipboard.writeText(shareCardText);
      }
      showToast("Progress card copied to clipboard!");
    } catch (_) {
      showToast("Could not access clipboard.");
    }
  });

  document.getElementById("btn-sync").addEventListener("click", async () => {
    const out = document.getElementById("sync-result");
    try {
      const picked = await ipc("pick_folder"); if (!picked.path) return;
      const res = await ipc("sync_folder", { path: picked.path });
      const r = res.report;
      const skipped = Array.isArray(r.skipped_games) ? r.skipped_games : [];
      const skipWarn = skipped.length
        ? ` Skipped ${skipped.length} game(s) with invalid manifests (${skipped.map((s) => s.game_id).join(", ")}).`
        : "";
      out.textContent = `Synced with ${picked.path} — pushed ${r.pushed_snapshots} snap(s)/${r.pushed_blobs} blob(s), pulled ${r.pulled_snapshots} snap(s)/${r.pulled_blobs} blob(s), ${r.conflicts.length} conflict(s).${skipWarn}`;
      if (r.conflicts && r.conflicts.length) {
        const cmpBtn = document.createElement("button");
        cmpBtn.type = "button";
        cmpBtn.className = "btn-glass-sm";
        cmpBtn.style.marginLeft = "8px";
        cmpBtn.textContent = "Compare Conflicts";
        cmpBtn.addEventListener("click", () => openConflictCompare(r.conflicts[0]));
        out.appendChild(cmpBtn);
      }
      out.classList.remove("hidden"); await scan(false);
    } catch (err) { out.textContent = `Sync error: ${err.message}`; out.classList.remove("hidden"); }
  });

  async function refreshDriveStatus() {
    try {
      const st = await ipc("drive_status");
      const statusEl = document.getElementById("drive-status-text");
      const btnConnect = document.getElementById("btn-drive-connect");
      const btnSync = document.getElementById("btn-drive-sync");
      const btnPause = document.getElementById("btn-drive-pause");
      const btnDisconnect = document.getElementById("btn-drive-disconnect");
      if (st.clientId && !document.getElementById("drive-client-id-input").value) {
        document.getElementById("drive-client-id-input").value = st.clientId;
      }
      if (st.connected) {
        btnConnect.classList.add("hidden");
        btnSync.classList.remove("hidden");
        btnPause.classList.remove("hidden");
        btnDisconnect.classList.remove("hidden");
        btnPause.textContent = st.paused ? "Resume" : "Pause";
        const acct = st.accountEmail || "Google Drive connected";
        const space = st.limitBytes
          ? `${formatBytes(st.usedBytes || 0)} / ${formatBytes(st.limitBytes)}`
          : "quota unknown";
        const last = st.lastSyncUnix ? `Last sync ${formatTime(st.lastSyncUnix)}` : "Not synced yet";
        const stateTag = st.paused ? " · PAUSED" : (st.offlineQueued ? " · Offline retry queued" : "");
        statusEl.textContent = `${acct} · ${space} · ${last}${stateTag}`;
      } else {
        btnConnect.classList.remove("hidden");
        btnSync.classList.add("hidden");
        btnPause.classList.add("hidden");
        btnDisconnect.classList.add("hidden");
        statusEl.textContent = "Not connected. Create a Google Cloud Desktop OAuth Client ID (In production) to connect.";
      }
    } catch (_) {}
  }

  document.getElementById("chk-drive-encrypt").addEventListener("change", async (e) => {
    try {
      await ipc("save_settings", { driveEncryptEnabled: Boolean(e.target.checked) });
      showToast(e.target.checked
        ? "Encryption enabled — warning: a lost password means lost backups"
        : "Drive encryption requirement disabled");
    } catch (err) { showToast(`Settings error: ${err.message}`); }
  });

  document.getElementById("btn-drive-connect").addEventListener("click", async () => {
    const out = document.getElementById("drive-result");
    const cid = document.getElementById("drive-client-id-input").value.trim();
    try {
      await ipc("save_settings", { driveClientId: cid });
      const res = await ipc("drive_connect", { clientId: cid });
      out.textContent = `Connected to ${res.accountEmail || "Google Drive"}.`;
      out.classList.remove("hidden");
      await refreshDriveStatus();
    } catch (err) { out.textContent = `Connect error: ${err.message}`; out.classList.remove("hidden"); }
  });

  document.getElementById("btn-drive-sync").addEventListener("click", async () => {
    const out = document.getElementById("drive-result");
    try {
      const res = await ipc("drive_sync_now");
      const r = res.report;
      out.textContent = `Drive sync complete — pushed ${r.pushed_snapshots} snap(s)/${r.pushed_blobs} blob(s), pulled ${r.pulled_snapshots} snap(s)/${r.pulled_blobs} blob(s), ${r.conflicts.length} conflict(s).`;
      out.classList.remove("hidden");
      await refreshDriveStatus();
      await scan(false);
    } catch (err) {
      out.textContent = `Drive sync error: ${err.message}`;
      out.classList.remove("hidden");
      await refreshDriveStatus();
    }
  });

  document.getElementById("btn-drive-pause").addEventListener("click", async () => {
    try {
      await ipc("drive_toggle_pause");
      await refreshDriveStatus();
    } catch (err) { showToast(`Drive pause error: ${err.message}`); }
  });

  document.getElementById("btn-drive-disconnect").addEventListener("click", async () => {
    const out = document.getElementById("drive-result");
    try {
      await ipc("drive_disconnect");
      out.textContent = "Disconnected and revoked Google Drive token.";
      out.classList.remove("hidden");
      await refreshDriveStatus();
    } catch (err) { out.textContent = `Disconnect error: ${err.message}`; out.classList.remove("hidden"); }
  });
  document.getElementById("btn-verify").addEventListener("click", async () => {
    const out = document.getElementById("verify-result");
    try {
      const res = await ipc("verify"); const r = res.report;
      const q = Array.isArray(r.quarantined_manifests) ? r.quarantined_manifests : [];
      const qWarn = q.length ? ` Warning: ${q.length} corrupt snapshot manifest(s) quarantined (${q.join(", ")}).` : "";
      out.textContent = (r.ok ? `Healthy — verified ${r.snapshots_checked} snapshot(s) and ${r.blobs_checked} unique Zstd blob(s).` : `Corrupt — ${r.missing_blobs.length} missing, ${r.corrupt_blobs.length} bad hash(es).`) + qWarn;
      out.classList.remove("hidden");
    } catch (err) { out.textContent = `Verify error: ${err.message}`; out.classList.remove("hidden"); }
  });
  document.getElementById("btn-clean").addEventListener("click", async () => {
    const out = document.getElementById("clean-result");
    const keep = Math.max(1, parseInt(document.getElementById("clean-keep").value || "10", 10));
    try {
      const res = await ipc("clean", { keep }); const r = res.report;
      out.textContent = `Pruned ${r.snapshots_pruned} unpinned snapshot(s), removed ${r.blobs_removed} orphan blob(s), reclaimed ${formatBytes(r.bytes_reclaimed)}.`;
      out.classList.remove("hidden"); await scan(false);
    } catch (err) { out.textContent = `Clean error: ${err.message}`; out.classList.remove("hidden"); }
  });
  document.getElementById("btn-save-sgdb").addEventListener("click", async () => {
    const key = document.getElementById("sgdb-key-input").value.trim();
    const st = document.getElementById("sgdb-status");
    try {
      await ipc("save_settings", { steamgriddbApiKey: key, clearCache: false });
      st.textContent = key ? "Saved SteamGridDB API key locally. Fetching missing posters & heroes…" : "Cleared SteamGridDB API key.";
      st.classList.remove("hidden");
      if (key) triggerArtworkFetch(true);
    } catch (err) { st.textContent = `Save error: ${err.message}`; st.classList.remove("hidden"); }
  });
  document.getElementById("btn-save-nexus").addEventListener("click", async () => {
    const key = document.getElementById("nexus-key-input").value.trim();
    const st = document.getElementById("nexus-status");
    try {
      await ipc("save_settings", { nexusApiKey: key, clearCache: false });
      st.textContent = key ? "Saved Nexus Mods API key locally in settings.json." : "Cleared Nexus Mods API key.";
      st.classList.remove("hidden");
    } catch (err) { st.textContent = `Save error: ${err.message}`; st.classList.remove("hidden"); }
  });
  document.getElementById("btn-toggle-nxm").addEventListener("click", async () => {
    const btn = document.getElementById("btn-toggle-nxm");
    const st = document.getElementById("nexus-status");
    const nextEnable = btn.dataset.registered !== "1";
    try {
      const r = await ipc("toggle_nxm_handler", { enable: nextEnable });
      btn.dataset.registered = r.registered ? "1" : "0";
      btn.textContent = r.registered ? "Unregister nxm:// Handler" : "Register nxm:// Handler";
      st.textContent = r.registered
        ? "Registered nxm:// handler for your Windows account (no admin required)."
        : "Unregistered nxm:// handler.";
      st.classList.remove("hidden");
    } catch (err) { st.textContent = err.message; st.classList.remove("hidden"); }
  });

  document.getElementById("btn-refresh-art").addEventListener("click", async () => {
    const st = document.getElementById("sgdb-status");
    try {
      await ipc("save_settings", { clearCache: true });
      st.textContent = "Cleared cover cache — safely re-fetching all artwork…";
      st.classList.remove("hidden");
      allGames.forEach((g) => { g.coverUrl = null; g.heroUrl = null; });
      if (activeView === "library" || activeView === "backed") renderLibrary();
      else if (activeView === "home") renderHome();
      triggerArtworkFetch(true);
    } catch (err) { st.textContent = `Error: ${err.message}`; st.classList.remove("hidden"); }
  });

  const dialog = document.getElementById("custom-dialog");
  document.getElementById("btn-add-custom").addEventListener("click", () => dialog.showModal());
  document.getElementById("btn-cancel-custom").addEventListener("click", () => dialog.close());
  document.getElementById("btn-pick-custom").addEventListener("click", async () => {
    const picked = await ipc("pick_folder"); if (picked.path) document.getElementById("custom-path").value = picked.path;
  });
  document.getElementById("custom-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    try {
      await ipc("add_custom", {
        name: document.getElementById("custom-name").value,
        sourceKind: document.getElementById("custom-kind").value,
        path: document.getElementById("custom-path").value,
        note: document.getElementById("custom-note").value,
      });
      dialog.close(); e.target.reset(); showToast("Custom save folder registered.");
      await scan(true);
    } catch (err) { showToast(`Add failed: ${err.message}`); }
  });

  document.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") { e.preventDefault(); document.getElementById("search-input").focus(); }
    if (e.key === "Escape") closeDrawer();
    if (activeView === "home" && document.activeElement.tagName !== "INPUT") {
      if (e.key === "ArrowRight") { const n = Math.max(1, featuredPool().slice(0, 6).length); advanceHero((heroIndex + 1) % n); }
      if (e.key === "ArrowLeft") { const n = Math.max(1, featuredPool().slice(0, 6).length); advanceHero((heroIndex - 1 + n) % n); }
    }
  });

  const opCancelBtn = document.getElementById("btn-op-cancel");
  if (opCancelBtn) {
    opCancelBtn.addEventListener("click", () => {
      ipc("cancel_op").catch(() => {});
      activeOps.clear();
      refreshOpStatusPill();
      showToast("Cancellation requested…");
    });
  }

  scan(true).then(async () => {
    try {
      const init = await ipc("consume_initial_nxm");
      if (init && init.url) {
        openInstallModal(null, null);
        document.getElementById("install-busy").classList.remove("hidden");
        document.getElementById("install-busy-label").textContent = "Resolving Nexus Mods nxm:// download link…";
        await ipc("resolve_nxm", { url: init.url });
      }
    } catch (_) {}
  });
})();
