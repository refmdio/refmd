import { normalizeAllowedOrigin, originToMatchPattern } from "./origins.js";

const api = globalThis.browser ?? globalThis.chrome;

const httpsBanner = document.getElementById("https-banner");
const grantHttpsBtn = document.getElementById("grant-https");
const loopbackBanner = document.getElementById("loopback-banner");
const grantLoopbackBtn = document.getElementById("grant-loopback");
const siteBadge = document.getElementById("site-badge");
const currentOriginEl = document.getElementById("current-origin");
const toggleSiteBtn = document.getElementById("toggle-site");
const originsListEl = document.getElementById("origins-list");
const errorBox = document.getElementById("error-box");

let activeTab = null;
let currentOrigin = null;
let state = {
  defaultOrigins: [],
  customOrigins: [],
  hasHttpsPermission: false,
  hasLoopbackPermission: false,
};

function showError(msg) {
  if (!msg) {
    errorBox.textContent = "";
    errorBox.classList.add("hidden");
    return;
  }
  errorBox.textContent = msg;
  errorBox.classList.remove("hidden");
}

function render() {
  httpsBanner.classList.toggle("hidden", state.hasHttpsPermission);
  loopbackBanner?.classList.toggle("hidden", Boolean(state.hasLoopbackPermission));

  const isDefault =
    currentOrigin !== null && state.defaultOrigins.includes(currentOrigin);
  const isCustom =
    currentOrigin !== null && state.customOrigins.includes(currentOrigin);

  if (!currentOrigin) {
    currentOriginEl.textContent = "Not an HTTPS or localhost page";
    siteBadge.textContent = "Inactive";
    siteBadge.classList.remove("active");
    toggleSiteBtn.classList.add("hidden");
  } else {
    currentOriginEl.textContent = currentOrigin;
    if (isDefault) {
      siteBadge.textContent = "Enabled (default)";
      siteBadge.classList.add("active");
      toggleSiteBtn.classList.add("hidden");
    } else if (isCustom) {
      siteBadge.textContent = "Enabled";
      siteBadge.classList.add("active");
      toggleSiteBtn.textContent = "Disable on this site";
      toggleSiteBtn.classList.remove("primary", "hidden");
    } else {
      siteBadge.textContent = "Not enabled";
      siteBadge.classList.remove("active");
      toggleSiteBtn.textContent = "Enable for this RefMD site";
      toggleSiteBtn.classList.add("primary");
      toggleSiteBtn.classList.remove("hidden");
    }
  }

  originsListEl.textContent = "";
  for (const origin of state.defaultOrigins) {
    const li = document.createElement("li");
    li.className = "origin-item";
    const span = document.createElement("span");
    span.className = "mono";
    span.textContent = origin;
    const tag = document.createElement("span");
    tag.className = "origin-tag";
    tag.textContent = "default";
    li.append(span, tag);
    originsListEl.append(li);
  }
  for (const origin of state.customOrigins) {
    const li = document.createElement("li");
    li.className = "origin-item";
    const span = document.createElement("span");
    span.className = "mono";
    span.textContent = origin;
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "remove-btn";
    btn.textContent = "Remove";
    btn.addEventListener("click", () => disableOrigin(origin));
    li.append(span, btn);
    originsListEl.append(li);
  }
}

async function refresh() {
  showError("");
  const tabs = await api.tabs.query({ active: true, currentWindow: true });
  activeTab = tabs[0] ?? null;
  currentOrigin = normalizeAllowedOrigin(activeTab?.url);
  const reply = await api.runtime.sendMessage({ kind: "get_status" });
  if (!reply?.ok) {
    showError(reply?.error || "Could not read extension status.");
    return;
  }
  state = reply;
  render();
}

async function disableOrigin(origin) {
  showError("");
  const tabId = currentOrigin === origin ? activeTab?.id : undefined;
  const reply = await api.runtime.sendMessage({
    kind: "disable_origin",
    origin,
    tabId,
  });
  if (!reply?.ok) {
    showError(reply?.error || "Could not remove origin.");
    return;
  }
  await refresh();
}

grantHttpsBtn.addEventListener("click", async () => {
  showError("");
  try {
    const granted = await api.permissions.request({
      origins: ["https://*/*"],
    });
    if (!granted) {
      showError("HTTPS access was not granted.");
    }
  } catch (err) {
    showError(err instanceof Error ? err.message : String(err));
  }
  await refresh();
});

grantLoopbackBtn?.addEventListener("click", async () => {
  showError("");
  try {
    const granted = await api.permissions.request({
      origins: ["http://localhost/*", "http://127.0.0.1/*"],
    });
    if (!granted) {
      showError("Local loopback access was not granted.");
    }
  } catch (err) {
    showError(err instanceof Error ? err.message : String(err));
  }
  await refresh();
});

toggleSiteBtn.addEventListener("click", async () => {
  if (!currentOrigin) {
    return;
  }
  showError("");
  const isCustom = state.customOrigins.includes(currentOrigin);
  if (isCustom) {
    await disableOrigin(currentOrigin);
    return;
  }

  try {
    const pattern = originToMatchPattern(currentOrigin);
    if (!pattern) {
      showError("Invalid origin.");
      return;
    }
    const hasPerm = await api.permissions.contains({ origins: [pattern] });
    if (!hasPerm) {
      const granted = await api.permissions.request({ origins: [pattern] });
      if (!granted) {
        showError("Permission for this RefMD origin was not granted.");
        return;
      }
    }
    const reply = await api.runtime.sendMessage({
      kind: "enable_origin",
      origin: currentOrigin,
      tabId: activeTab?.id,
    });
    if (!reply?.ok) {
      showError(reply?.error || "Could not enable this origin.");
      return;
    }
  } catch (err) {
    showError(err instanceof Error ? err.message : String(err));
  }
  await refresh();
});

refresh().catch((err) => {
  showError(err instanceof Error ? err.message : String(err));
});
