(() => {
  const img = document.getElementById("stage-img");
  const cap = document.getElementById("stage-caption");
  document.querySelectorAll(".shot-tab").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".shot-tab").forEach((b) => b.classList.toggle("active", b === btn));
      img.style.opacity = "0.25";
      setTimeout(() => {
        img.src = btn.dataset.shot;
        cap.textContent = btn.dataset.caption;
        img.style.opacity = "1";
      }, 140);
    });
  });

  const copyBtn = document.getElementById("copy-cli");
  if (copyBtn) {
    copyBtn.addEventListener("click", async () => {
      const text = document.getElementById("cli-snippet").textContent;
      try {
        await navigator.clipboard.writeText(text);
        copyBtn.textContent = "Copied!";
        setTimeout(() => (copyBtn.textContent = "Copy"), 1800);
      } catch (_) {
        copyBtn.textContent = "Copy manually";
      }
    });
  }
})();
