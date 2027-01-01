import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");
const outDir = process.argv[2] || path.join(repoRoot, "target", "ui-preview");
fs.mkdirSync(outDir, { recursive: true });

const indexHtml = fs.readFileSync(path.join(repoRoot, "app/static/index.html"), "utf8");
const tokensCss = fs.readFileSync(path.join(repoRoot, "app/static/tokens.css"), "utf8");
const stylesCss = fs.readFileSync(path.join(repoRoot, "app/static/styles.css"), "utf8");
const b64 = (rel) => fs.readFileSync(path.join(repoRoot, rel)).toString("base64");
const fontCss = [
  `@font-face{font-family:"Bricolage Grotesque";font-style:normal;font-weight:700;font-display:swap;src:url("data:font/woff2;base64,${b64("app/static/fonts/bricolage-grotesque-700.woff2")}") format("woff2");}`,
  `@font-face{font-family:"Atkinson Hyperlegible Next";font-style:normal;font-weight:400;font-display:swap;src:url("data:font/woff2;base64,${b64("app/static/fonts/atkinson-hyperlegible-next-400.woff2")}") format("woff2");}`,
  `@font-face{font-family:"Atkinson Hyperlegible Next";font-style:normal;font-weight:700;font-display:swap;src:url("data:font/woff2;base64,${b64("app/static/fonts/atkinson-hyperlegible-next-700.woff2")}") format("woff2");}`,
].join("\n");
const jsParts = [
  "app/static/modules/ipc.js",
  "app/static/modules/format.js",
  "app/static/modules/health.js",
  "app/static/modules/blocks.js",
  "app/static/app.js",
].map((rel) => fs.readFileSync(path.join(repoRoot, rel), "utf8"));

const mockBootstrap = `
(() => {
  const MOCK_GAMES = [
    {
      gameId: "steam-367520",
      gameName: "Hollow Knight",
      sourceKind: "steam",
      sourceApp: "Steam",
      externalId: "367520",
      path: "D:\\\\MockSaves\\\\HollowKnight",
      fileCount: 1,
      totalBytes: 96,
      totalFormatted: "96 B",
      lastModifiedUnix: 1798742400,
      lastModifiedUtc: "2026-12-31T18:40:00Z",
      playtime: "34h 15m",
      coverUrl: null,
      heroUrl: null,
      canPlay: true,
      launchLabel: "Steam",
      launchPath: "steam://rungameid/367520",
      snapshotCount: 2,
      healthySnapshotCount: 1,
      unhealthySnapshotCount: 1,
      latestSnapshotUtc: "2026-12-31T18:40:00Z",
      latestHealthWarning: "Save shrank sharply (12288 -> 96 bytes, <10% of last healthy snapshot)",
      lastHealthySnapshotId: "1798656000-4a7d1ed4",
      lastHealthySnapshotUtc: "2026-12-30T18:40:00Z",
      note: null,
      hasSave: true,
      favorite: false,
      totalPlayedSeconds: 123300,
      lastPlayedUnix: 1798742000,
      activeSinceUnix: null,
      franchiseKey: "hollowknight",
      recentBlocks: [
        { id: "1798742400-9f1a2b3c", totalBytes: 96, isHealthy: false, pinned: false },
        { id: "1798656000-4a7d1ed4", totalBytes: 12288, isHealthy: true, pinned: true }
      ],
      saveRoots: []
    },
    {
      gameId: "steam-2379780",
      gameName: "Balatro",
      sourceKind: "steam",
      sourceApp: "Steam",
      externalId: "2379780",
      path: "D:\\\\MockSaves\\\\Balatro",
      fileCount: 3,
      totalBytes: 65740,
      totalFormatted: "64.2 KiB",
      lastModifiedUnix: 1798656000,
      lastModifiedUtc: "2026-12-30T18:40:00Z",
      playtime: "19h 05m",
      coverUrl: null,
      heroUrl: null,
      canPlay: false,
      launchLabel: null,
      launchPath: null,
      snapshotCount: 4,
      healthySnapshotCount: 4,
      unhealthySnapshotCount: 0,
      latestSnapshotUtc: "2026-12-30T18:40:00Z",
      latestHealthWarning: null,
      lastHealthySnapshotId: "1798656000-balatro4",
      lastHealthySnapshotUtc: "2026-12-30T18:40:00Z",
      note: null,
      hasSave: true,
      favorite: true,
      totalPlayedSeconds: 68700,
      lastPlayedUnix: 1798655000,
      activeSinceUnix: null,
      franchiseKey: "balatro",
      recentBlocks: [
        { id: "1798656000-balatro4", totalBytes: 65740, isHealthy: true, pinned: true },
        { id: "1798655000-balatro3", totalBytes: 51200, isHealthy: true, pinned: false },
        { id: "1798654000-balatro2", totalBytes: 40960, isHealthy: true, pinned: false }
      ],
      saveRoots: []
    }
  ];

  const MOCK_HISTORY = [
    {
      id: "1798742400-9f1a2b3c",
      game_id: "steam-367520",
      created_utc: "2026-12-31T18:40:00Z",
      file_count: 1,
      total_bytes: 96,
      device: "DESKTOP-MOCK",
      pinned: false,
      tree_hash: "deadbeef0123456789",
      health_warning: "Save shrank sharply (12288 -> 96 bytes, <10% of last healthy snapshot)"
    },
    {
      id: "1798656000-4a7d1ed4",
      game_id: "steam-367520",
      created_utc: "2026-12-30T18:40:00Z",
      file_count: 3,
      total_bytes: 12288,
      device: "DESKTOP-MOCK",
      pinned: true,
      tree_hash: "a1b2c3d4e5f6071829",
      health_warning: null
    }
  ];

  window.ipc = {
    postMessage(raw) {
      const msg = JSON.parse(raw);
      const reply = (data) => setTimeout(() => window.__slotoneReceive({ id: msg.id, ok: true, data }), 5);
      switch (msg.action) {
        case "get_settings":
          return reply({ username: "Player", theme: document.documentElement.dataset.theme || "dark" });
        case "scan":
          return reply({
            games: MOCK_GAMES,
            memoryCards: [],
            recentSnapshots: [
              {
                gameId: "steam-367520",
                gameName: "Hollow Knight",
                sourceKind: "steam",
                sourceApp: "Steam",
                snapshotId: "1798742400-9f1a2b3c",
                createdUtc: "2026-12-31T18:40:00Z",
                fileCount: 1,
                totalBytes: 96,
                totalFormatted: "96 B",
                isHealthy: false,
                healthWarning: "Save shrank sharply (12288 -> 96 bytes, <10% of last healthy snapshot)"
              }
            ],
            stats: { totalGames: 2, backedUpGames: 2, totalSnapshots: 6, totalSizeBytes: 65836 },
            vaultDir: "D:\\\\MockVault"
          });
        case "history":
          return reply({ snapshots: MOCK_HISTORY });
        case "game_details":
          return reply({ diskSize: "1.2 GiB", version: "1.5.78", telemetry: { favorite: false, totalSeconds: 123300, sessions: [] } });
        case "save_files":
          return reply({ files: [] });
        case "fetch_artwork_bg":
          return reply({ started: false, total: 0 });
        default:
          return reply({});
      }
    }
  };
})();
`;

const chromeCandidates = [
  process.env.CHROME_BIN,
  "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
  "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  "/usr/bin/google-chrome",
  "/usr/bin/chromium",
  "/usr/bin/chromium-browser",
].filter(Boolean);

const browserExe = chromeCandidates.find((p) => fs.existsSync(p));

for (const theme of ["dark", "light"]) {
  const html = indexHtml
    .replace('data-theme="dark"', `data-theme="${theme}"`)
    .replace("/*__SLOTONE_CSS__*/", `${fontCss}\n${tokensCss}\n${stylesCss}`)
    .replace("/*__SLOTONE_JS__*/", `${mockBootstrap}\n${jsParts.join("\n")}`);
  const htmlPath = path.join(outDir, `preview-${theme}.html`);
  fs.writeFileSync(htmlPath, html, "utf8");

  if (browserExe) {
    const pngPath = path.join(outDir, `preview-${theme}.png`);
    execFileSync(
      browserExe,
      [
        "--headless",
        "--disable-gpu",
        "--hide-scrollbars",
        "--window-size=1420,890",
        "--virtual-time-budget=2000",
        `--screenshot=${pngPath}`,
        pathToFileURL(htmlPath).href,
      ],
      { stdio: "pipe" },
    );
    console.log(`Captured ${pngPath}`);
  } else {
    console.log(`Wrote ${htmlPath} (no headless browser found for PNG capture)`);
  }
}
