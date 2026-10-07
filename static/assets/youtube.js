(() => {
  const urlInput = document.querySelector("#youtube-url");
  if (!urlInput) return;

  const button = document.querySelector("#youtube-lookup");
  const status = document.querySelector("#youtube-status");
  const titleInput = document.querySelector("#title");
  const artistInput = document.querySelector("#artist");
  let timer;
  let controller;
  let requestId = 0;
  let lastLookup = "";

  function setStatus(message, isError = false) {
    status.textContent = message;
    status.classList.toggle("chat-status-error", isError);
  }

  function looksLikeYouTubeUrl(value) {
    try {
      const url = new URL(value);
      const host = url.hostname.toLowerCase();
      if (!["http:", "https:"].includes(url.protocol)) return false;
      if (host === "youtu.be") return Boolean(url.pathname.split("/").filter(Boolean)[0]);
      if (!["youtube.com", "www.youtube.com", "m.youtube.com", "music.youtube.com"].includes(host)) return false;
      if (url.pathname === "/watch") return url.searchParams.has("v") || url.searchParams.has("list");
      if (url.pathname === "/playlist") return url.searchParams.has("list");
      const parts = url.pathname.split("/").filter(Boolean);
      return ["shorts", "embed", "live"].includes(parts[0]) && Boolean(parts[1]);
    } catch {
      return false;
    }
  }

  async function lookup(value = urlInput.value.trim()) {
    if (!value || button.disabled) return;
    clearTimeout(timer);
    controller?.abort();
    controller = new AbortController();
    const currentRequest = ++requestId;
    button.disabled = true;
    lastLookup = value;
    setStatus("Looking up YouTube video metadata…");

    try {
      const response = await fetch(button.dataset.endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/json", Accept: "application/json" },
        body: JSON.stringify({ url: value }),
        signal: controller.signal,
      });
      const result = await response.json();
      if (!response.ok) throw new Error(result.error || "YouTube metadata could not be retrieved.");
      if (currentRequest !== requestId || urlInput.value.trim() !== value) return;

      if (!titleInput.value.trim()) titleInput.value = result.title || "";
      if (!artistInput.value.trim()) artistInput.value = result.artist || "";
      setStatus("YouTube details filled in where available. Review them before adding the song.");
    } catch (error) {
      if (error instanceof DOMException && error.name === "AbortError") return;
      if (currentRequest === requestId) {
        setStatus(error instanceof Error ? error.message : "YouTube metadata could not be retrieved.", true);
      }
    } finally {
      if (currentRequest === requestId) button.disabled = false;
    }
  }

  button.addEventListener("click", () => lookup());
  urlInput.addEventListener("input", () => {
    clearTimeout(timer);
    controller?.abort();
    requestId += 1;
    button.disabled = false;
    lastLookup = "";
    const value = urlInput.value.trim();
    if (looksLikeYouTubeUrl(value)) {
      timer = setTimeout(() => {
        if (value !== lastLookup) lookup(value);
      }, 450);
    }
  });
  urlInput.addEventListener("change", () => {
    if (urlInput.value.trim() && urlInput.value.trim() !== lastLookup) lookup();
  });
})();
