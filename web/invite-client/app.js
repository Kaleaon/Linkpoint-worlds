/**
 * Linkpoint Worlds — Interactive Onboarding, Deep-Link Invites, and D19 Identity Backup Client.
 */
import { copyTextWithFallback } from "../shared/clipboard.js";

(function () {
  const C = window.LinkpointCrypto;
  const QR = window.LinkpointQR;
  const A11y = window.LinkpointA11y;

  let backupModalCtrl = null;
  let restoreModalCtrl = null;
  let backupTabsCtrl = null;
  let restoreTabsCtrl = null;

  // Segregated federated storage keys (isolated from any SL credentials)
  const KEY_LOCAL_ENTROPY = "linkpoint.worlds.federated.did.v2.entropy";
  const KEY_LOCAL_ROOT_SEED = "linkpoint.worlds.federated.did.v2.root_seed";
  const KEY_ONBOARDING = "linkpoint.worlds.federated.onboarding.v1";
  const KEY_ASSET_REGISTRY = "linkpoint.worlds.federated.assets.v1";
  // Simulates OS-synced passkey vault (separate from local app data so wiping app data preserves OS passkey)
  const KEY_OS_PASSKEY_CLOUD = "linkpoint.worlds.os_passkey_cloud.v2";

  const state = {
    identity: null,
    selectedMode: "direct",
    activeSession: null,
    lastAttemptedInvite: "",
    onboarding: {
      completedSessions: 0,
      protected: false,
      promptDismissed: false,
    },
    lastExportedVaultB64: "",
    pendingUploadedVaultBytes: null,
  };

  function loadOnboarding() {
    try {
      const raw = localStorage.getItem(KEY_ONBOARDING);
      if (raw) state.onboarding = { ...state.onboarding, ...JSON.parse(raw) };
    } catch (_) {}
  }

  function saveOnboarding() {
    localStorage.setItem(KEY_ONBOARDING, JSON.stringify(state.onboarding));
  }

  function getOrCreateAssetState(did, displayName) {
    let registry = {};
    try {
      registry = JSON.parse(localStorage.getItem(KEY_ASSET_REGISTRY) || "{}");
    } catch (_) {}
    if (!registry[did]) {
      registry[did] = {
        owner_did: did,
        display_name: displayName || "Nova",
        avatar: "Starlight Explorer Avatar",
        inventory: ["Celestial Lantern", "Planet Glider", "Campfire Prop"],
        receipts: ["Creator Receipt #4091 (Verified)", "Creator Receipt #4108 (Verified)"],
      };
      localStorage.setItem(KEY_ASSET_REGISTRY, JSON.stringify(registry));
    }
    return registry[did];
  }

  function showToast(msg) {
    const el = document.getElementById("toast");
    el.textContent = msg;
    el.classList.remove("hidden");
    setTimeout(() => el.classList.add("hidden"), 2800);
  }

  function shortDid(did) {
    if (!did || did.length < 20) return did || "";
    return `${did.slice(0, 14)}...${did.slice(-6)}`;
  }

  function persistLocalIdentity(identity) {
    if (identity.entropyBytes && identity.entropyBytes.length === 32) {
      localStorage.setItem(KEY_LOCAL_ENTROPY, C.toBase64Url(identity.entropyBytes));
      localStorage.removeItem(KEY_LOCAL_ROOT_SEED);
    } else {
      localStorage.removeItem(KEY_LOCAL_ENTROPY);
      localStorage.setItem(KEY_LOCAL_ROOT_SEED, C.toBase64Url(identity.rootSeedBytes));
    }
  }

  async function ensureFirstLaunchIdentity() {
    await C.ensureWasmReady();
    const entropyB64 = localStorage.getItem(KEY_LOCAL_ENTROPY);
    const rootSeedB64 = localStorage.getItem(KEY_LOCAL_ROOT_SEED);

    if (entropyB64) {
      state.identity = await C.deriveIdentityFromEntropy(C.fromBase64Url(entropyB64));
    } else if (rootSeedB64) {
      state.identity = await C.deriveIdentityFromRootSeed(C.fromBase64Url(rootSeedB64));
    } else {
      const entropy = C.generateEntropy();
      state.identity = await C.deriveIdentityFromEntropy(entropy);
      persistLocalIdentity(state.identity);
    }
    getOrCreateAssetState(state.identity.did, document.getElementById("input-display-name").value);
    renderIdentityChrome();
  }

  function renderIdentityChrome() {
    const did = state.identity.did;
    document.getElementById("identity-did-short").textContent = shortDid(did);
    document.getElementById("profile-did-full").textContent = did;

    const dot = document.getElementById("identity-status-dot");
    const label = document.getElementById("identity-status-label");
    const topBtn = document.getElementById("btn-open-backup-top");

    if (state.onboarding.protected) {
      dot.classList.add("protected");
      label.textContent = "Identity Protected";
      topBtn.classList.remove("hidden");
    } else {
      dot.classList.remove("protected");
      label.textContent = "Local Identity";
      if (state.onboarding.completedSessions > 0) {
        topBtn.classList.remove("hidden");
      } else {
        topBtn.classList.add("hidden");
      }
    }

    // Non-blocking "Protect Your Identity" prompt ONLY after completing first world session
    const shouldPrompt =
      !state.activeSession &&
      state.onboarding.completedSessions >= 1 &&
      !state.onboarding.protected &&
      !state.onboarding.promptDismissed;
    document.getElementById("protect-banner").classList.toggle("hidden", !shouldPrompt);

    // Render portable profile assets
    const assets = getOrCreateAssetState(did, document.getElementById("input-display-name").value);
    const invEl = document.getElementById("inventory-list");
    invEl.innerHTML = "";
    [assets.avatar, ...assets.inventory].forEach((item) => {
      const chip = document.createElement("span");
      chip.className = "asset-chip";
      chip.textContent = item;
      invEl.appendChild(chip);
    });

    const recEl = document.getElementById("receipts-list");
    recEl.innerHTML = "";
    assets.receipts.forEach((rcpt) => {
      const chip = document.createElement("span");
      chip.className = "asset-chip";
      chip.textContent = rcpt;
      recEl.appendChild(chip);
    });
  }

  function showInviteError(res) {
    const banner = document.getElementById("invite-error-banner");
    document.getElementById("invite-error-message").textContent = res.message;
    const retryBtn = document.getElementById("btn-error-retry");
    retryBtn.classList.toggle("hidden", res.action !== "retry");
    banner.classList.remove("hidden");
  }

  function hideInviteError() {
    document.getElementById("invite-error-banner").classList.add("hidden");
  }

  function randomHex(byteLen) {
    const bytes = crypto.getRandomValues(new Uint8Array(byteLen));
    return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  }

  const HOST_MODE_PRESETS = Object.freeze({
    direct: {
      manifold: "sphere",
      radius: 64,
      ttlSecs: 60 * 60 * 2,
      summary:
        "Personal invite (64 m Sphere Planetoid, 2-hour link). Protocol v1 uses the same secure link format for 1-on-1 and group sessions; share privately with one friend.",
    },
    gossip_swarm: {
      manifold: "ring",
      radius: 256,
      ttlSecs: 60 * 60 * 6,
      summary:
        "Group invite (256 m Ring World, 6-hour link). Protocol v1 uses the same secure link format for 1-on-1 and group sessions; share with your group.",
    },
  });

  async function buildHostInvite(worldName, _hostName, mode) {
    const preset =
      mode === "gossip_swarm"
        ? HOST_MODE_PRESETS.gossip_swarm
        : HOST_MODE_PRESETS.direct;
    const payload = await C.createSignedInvite(state.identity, {
      worldName,
      manifold: preset.manifold,
      radius: preset.radius,
      expiresAt: Math.floor(Date.now() / 1000) + preset.ttlSecs,
    });
    const redirectBase = new URL("../invite/index.html", window.location.href).href;
    const links = C.buildInviteLinks(payload, redirectBase);
    return { payload, links, modeSummary: preset.summary };
  }

  function setInvitePanelOpen(isOpen) {
    const open = Boolean(isOpen);
    document.getElementById("invite-friends-panel").classList.toggle("hidden", !open);
    document.getElementById("btn-toggle-invite").setAttribute("aria-expanded", String(open));
  }

  function renderWorldScreen() {
    const s = state.activeSession;
    document.getElementById("start-screen").classList.toggle("hidden", Boolean(s));
    document.getElementById("world-screen").classList.toggle("hidden", !s);
    if (!s) {
      setInvitePanelOpen(false);
      renderIdentityChrome();
      return;
    }

    const modeLabel =
      s.mode === "gossip_swarm" ? "Group World (8+ Players)" : "Personal World (1-on-1)";
    document.getElementById("active-mode-badge").textContent = modeLabel;
    document.getElementById("active-world-title").textContent = s.worldName;
    document.getElementById("active-world-subtitle").textContent = s.isHost
      ? `You are hosting as ${s.hostName}. Click Invite Friends to share a link or QR code.`
      : `Connected to ${s.hostName}'s world automatically via invite link.`;

    const inviteBtn = document.getElementById("btn-toggle-invite");
    inviteBtn.classList.toggle("hidden", !s.isHost);

    if (s.isHost && s.invite) {
      document.getElementById("invite-https-preview").textContent = s.invite.links.httpsFragmentUrl;
      document.getElementById("invite-mode-note").textContent = s.invite.modeSummary || "";
      document.getElementById("invite-copy-fallback").classList.add("hidden");
      document.getElementById("btn-open-redirect-preview").href = s.invite.links.httpsFragmentUrl;
      document.getElementById("invite-qr-container").innerHTML = QR.renderQrSvg(
        s.invite.links.httpsFragmentUrl
      );
      document.getElementById("advanced-raw-ticket").textContent = `Raw ticket: ${s.invite.payload.t}`;
      document.getElementById("advanced-deep-link").textContent = `Desktop URI: ${s.invite.links.deepLink}`;
      document.getElementById("advanced-ticket-toggle").open = false;

      const directSwitch = document.getElementById("invite-switch-direct");
      const swarmSwitch = document.getElementById("invite-switch-swarm");
      const isDirect = s.mode === "direct";
      const isSwarm = s.mode === "gossip_swarm";
      directSwitch.className = isDirect ? "btn btn-primary" : "btn btn-secondary";
      directSwitch.setAttribute("aria-pressed", String(isDirect));
      swarmSwitch.className = isSwarm ? "btn btn-primary" : "btn btn-secondary";
      swarmSwitch.setAttribute("aria-pressed", String(isSwarm));

      const panelOpen = !document.getElementById("invite-friends-panel").classList.contains("hidden");
      inviteBtn.setAttribute("aria-expanded", String(panelOpen));
    } else {
      setInvitePanelOpen(false);
    }
    renderIdentityChrome();
  }

  async function enterHostedWorld(modeOverride) {
    hideInviteError();
    const worldName = document.getElementById("input-world-name").value.trim() || "My Planet";
    const hostName = document.getElementById("input-display-name").value.trim() || "Explorer";
    const mode = modeOverride || state.selectedMode;
    const invite = await buildHostInvite(worldName, hostName, mode);
    state.activeSession = {
      worldName,
      hostName,
      mode,
      isHost: true,
      invite,
    };
    renderWorldScreen();
  }

  async function joinFromInput(rawInput) {
    state.lastAttemptedInvite = rawInput;
    const res = await C.parseInviteInput(rawInput);
    if (!res.ok) {
      showInviteError(res);
      return false;
    }
    hideInviteError();
    const isRawTicket = res.kind === "raw_ticket";
    const worldName = isRawTicket ? "Direct World" : res.payload.n;
    const hostName = isRawTicket ? res.ticket.n.slice(0, 12) : "Friend";
    state.activeSession = {
      worldName,
      hostName,
      mode: isRawTicket ? "direct" : "gossip_swarm",
      isHost: false,
      invite: null,
    };
    renderWorldScreen();
    showToast(`Joined ${worldName}!`);
    return true;
  }

  function leaveActiveWorld() {
    if (!state.activeSession) return;
    state.activeSession = null;
    state.onboarding.completedSessions += 1;
    saveOnboarding();
    setInvitePanelOpen(false);
    renderWorldScreen();
  }

  // Backup modal helpers
  async function openBackupModal(initialTab = "passkey", triggerEl = null) {
    document.getElementById("phrase-copy-fallback").classList.add("hidden");
    switchBackupTab(initialTab);
    backupModalCtrl.open(triggerEl);
    const grid = document.getElementById("recovery-phrase-grid");
    grid.innerHTML = "";
    try {
      const phrase = await C.exportRecoveryPhrase(state.identity);
      phrase.split(" ").forEach((word, idx) => {
        const cell = document.createElement("div");
        cell.className = "phrase-word";
        cell.innerHTML = `<span>${idx + 1}.</span>${word}`;
        grid.appendChild(cell);
      });
      grid.dataset.phrase = phrase;
    } catch (err) {
      grid.dataset.phrase = "";
      const note = document.createElement("p");
      note.className = "muted";
      note.textContent = err.message;
      grid.appendChild(note);
    }
  }

  function switchBackupTab(tab) {
    backupTabsCtrl.activateById(`tab-backup-${tab}`);
  }

  function openRestoreModal(initialTab = "passkey", triggerEl = null) {
    document.getElementById("restore-error-msg").textContent = "";
    state.pendingUploadedVaultBytes = null;
    switchRestoreTab(initialTab);
    restoreModalCtrl.open(triggerEl);
  }

  function switchRestoreTab(tab) {
    restoreTabsCtrl.activateById(`tab-restore-${tab}`);
  }

  async function enablePasskeyBackup() {
    const statusEl = document.getElementById("passkey-backup-status");
    let prfSecret = null;
    let credId = "os-passkey-local";

    // Attempt real WebAuthn PRF credential if available in a secure context with hardware authenticator
    if (window.PublicKeyCredential && window.isSecureContext && navigator.credentials) {
      try {
        const challenge = crypto.getRandomValues(new Uint8Array(32));
        const userId = state.identity.rootSeedBytes.slice(0, 16);
        const cred = await navigator.credentials.create({
          publicKey: {
            challenge,
            rp: { name: "Linkpoint Worlds", id: window.location.hostname },
            user: {
              id: userId,
              name: state.identity.did,
              displayName: document.getElementById("input-display-name").value || "Explorer",
            },
            pubKeyCredParams: [{ type: "public-key", alg: -7 }],
            authenticatorSelection: { residentKey: "preferred", userVerification: "preferred" },
            extensions: {
              prf: { eval: { first: new TextEncoder().encode("linkpoint-worlds-prf-v1") } },
            },
          },
        });
        const ext = cred && cred.getClientExtensionResults ? cred.getClientExtensionResults() : {};
        if (ext.prf && ext.prf.results && ext.prf.results.first) {
          prfSecret = new Uint8Array(ext.prf.results.first);
          credId = cred.id;
        }
      } catch (_) {
        // Fall through gracefully to OS Keychain / Passkey simulator for non-hardware / test environments
      }
    }

    if (!prfSecret) {
      prfSecret = crypto.getRandomValues(new Uint8Array(32));
      credId = `os-passkey-${randomHex(6)}`;
    }

    const displayName = document.getElementById("input-display-name").value.trim() || "Explorer";
    const envelope = await C.encryptWithPasskeyPrf(state.identity, prfSecret, credId, {
      displayName,
    });
    // Stored in simulated OS-synced passkey cloud (separate from local app data)
    localStorage.setItem(
      KEY_OS_PASSKEY_CLOUD,
      JSON.stringify({ envelope, prf_b64: C.toBase64Url(prfSecret) })
    );

    state.onboarding.protected = true;
    saveOnboarding();
    renderIdentityChrome();
    statusEl.textContent =
      "Passkey lpvault/v1 backup enabled! Your encrypted identity is synced to your OS passkey.";
    statusEl.style.color = "#a7f3d0";
    showToast("Passkey backup enabled.");
  }

  async function commitRestoredIdentity(restoredIdentity, methodLabel, migrationWarning = null) {
    const ok = await C.verifyIdentityOwnership(restoredIdentity);
    if (!ok) throw new Error("Could not verify Ed25519 ownership of this identity.");

    persistLocalIdentity(restoredIdentity);
    state.identity = restoredIdentity;
    state.onboarding.protected = !migrationWarning;
    saveOnboarding();

    const assets = getOrCreateAssetState(restoredIdentity.did);
    restoreModalCtrl.close();
    const warningSuffix = migrationWarning ? ` ⚠️ ${migrationWarning}` : "";
    document.getElementById("restore-success-detail").textContent =
      `Verified ${shortDid(restoredIdentity.did)} via ${methodLabel}. Restored avatar (${assets.avatar}), ${assets.inventory.length} items, and ${assets.receipts.length} purchase receipts.${warningSuffix}`;
    document.getElementById("restore-success-banner").classList.remove("hidden");
    renderIdentityChrome();
    showToast(migrationWarning ? "Legacy identity imported — please seal a new .lpvault backup." : "Identity verified and restored!");
  }

  // Event wiring
  function bindEvents() {
    backupModalCtrl = A11y.createDialogController(document.getElementById("backup-modal"), {
      fallbackFocus: ["#btn-open-backup-top", "h1"],
    });
    restoreModalCtrl = A11y.createDialogController(document.getElementById("restore-modal"), {
      fallbackFocus: ["#btn-open-restore", "h1"],
    });
    backupTabsCtrl = A11y.initTabs(document.getElementById("backup-tablist"));
    restoreTabsCtrl = A11y.initTabs(document.getElementById("restore-tablist"));

    A11y.initRadioGroup(document.getElementById("session-mode-group"), {
      onSelect: (btn) => {
        state.selectedMode = btn.dataset.mode;
      },
    });

    document.getElementById("btn-enter-world").addEventListener("click", () => enterHostedWorld());
    document.getElementById("btn-leave-world").addEventListener("click", leaveActiveWorld);

    document.getElementById("btn-toggle-invite").addEventListener("click", () => {
      const isHidden = document.getElementById("invite-friends-panel").classList.contains("hidden");
      setInvitePanelOpen(isHidden);
    });

    document.getElementById("invite-switch-direct").addEventListener("click", async () => {
      if (state.activeSession && state.activeSession.isHost) {
        await enterHostedWorld("direct");
        setInvitePanelOpen(true);
      }
    });

    document.getElementById("invite-switch-swarm").addEventListener("click", async () => {
      if (state.activeSession && state.activeSession.isHost) {
        await enterHostedWorld("gossip_swarm");
        setInvitePanelOpen(true);
      }
    });

    document.getElementById("btn-copy-invite-link").addEventListener("click", async () => {
      if (!state.activeSession || !state.activeSession.invite) return;
      const url = state.activeSession.invite.links.httpsFragmentUrl;
      await copyTextWithFallback(url, {
        fallbackContainer: document.getElementById("invite-copy-fallback"),
        fallbackInput: document.getElementById("invite-copy-fallback-input"),
        onSuccess: () => {
          showToast("Invite link copied! Share it with friends to join in one click.");
        },
      });
    });

    document.getElementById("btn-join-world").addEventListener("click", () => {
      joinFromInput(document.getElementById("input-join-link").value);
    });

    document.getElementById("btn-error-retry").addEventListener("click", () => {
      joinFromInput(state.lastAttemptedInvite);
    });

    document.getElementById("btn-error-paste").addEventListener("click", () => {
      hideInviteError();
      const input = document.getElementById("input-join-link");
      input.focus();
      input.select();
    });

    document.getElementById("btn-error-dismiss").addEventListener("click", hideInviteError);

    document.getElementById("btn-protect-now").addEventListener("click", (ev) => {
      openBackupModal("passkey", ev.currentTarget);
    });
    document.getElementById("btn-open-backup-top").addEventListener("click", (ev) => {
      openBackupModal("passkey", ev.currentTarget);
    });
    document.getElementById("btn-protect-later").addEventListener("click", () => {
      state.onboarding.promptDismissed = true;
      saveOnboarding();
      renderIdentityChrome();
    });

    document.getElementById("btn-close-backup-modal").addEventListener("click", () => {
      backupModalCtrl.close();
    });

    document.getElementById("btn-enable-passkey-backup").addEventListener("click", enablePasskeyBackup);

    document.getElementById("btn-copy-phrase").addEventListener("click", async () => {
      const phrase = document.getElementById("recovery-phrase-grid").dataset.phrase || "";
      if (!phrase) return;
      await copyTextWithFallback(phrase, {
        fallbackContainer: document.getElementById("phrase-copy-fallback"),
        fallbackInput: document.getElementById("phrase-copy-fallback-input"),
        onSuccess: () => {
          showToast("24-word BIP-39 recovery phrase copied.");
        },
      });
    });

    document.getElementById("btn-confirm-phrase-saved").addEventListener("click", () => {
      state.onboarding.protected = true;
      saveOnboarding();
      renderIdentityChrome();
      showToast("Recovery phrase confirmed. Your identity is protected.");
    });

    document.getElementById("btn-download-kit").addEventListener("click", async () => {
      const pass = document.getElementById("input-kit-passphrase").value;
      const statusEl = document.getElementById("kit-export-status");
      const btn = document.getElementById("btn-download-kit");
      try {
        btn.disabled = true;
        statusEl.textContent = "Sealing lpvault/v1 with Argon2id in background worker...";
        statusEl.style.color = "#cbd5e1";

        const displayName = document.getElementById("input-display-name").value.trim() || "Explorer";
        const vaultBytes = await C.sealVaultWithPassphrase(state.identity, pass, { displayName });
        const vaultB64 = C.toBase64Url(vaultBytes);
        state.lastExportedVaultB64 = vaultB64;
        window.__lastExportedVaultB64 = vaultB64;

        const blob = new Blob([vaultBytes], { type: "application/octet-stream" });
        const a = document.createElement("a");
        a.href = URL.createObjectURL(blob);
        a.download = "linkpoint-identity.lpvault";
        a.click();

        state.onboarding.protected = true;
        saveOnboarding();
        renderIdentityChrome();
        statusEl.textContent =
          "Encrypted vault exported (linkpoint-identity.lpvault, lpvault/v1). Keep it offline.";
        statusEl.style.color = "#a7f3d0";
        showToast("Encrypted lpvault/v1 backup exported.");
      } catch (err) {
        statusEl.textContent = err.message;
        statusEl.style.color = "#fecaca";
      } finally {
        btn.disabled = false;
      }
    });

    document.getElementById("btn-open-restore").addEventListener("click", (ev) => {
      openRestoreModal("passkey", ev.currentTarget);
    });
    document.getElementById("btn-close-restore-modal").addEventListener("click", () => {
      restoreModalCtrl.close();
    });
    document.getElementById("btn-dismiss-restore-banner").addEventListener("click", () => {
      document.getElementById("restore-success-banner").classList.add("hidden");
    });

    // Simulate clean device install (wipes local app data while preserving OS passkey cloud)
    document.getElementById("btn-wipe-device").addEventListener("click", async () => {
      localStorage.removeItem(KEY_LOCAL_ENTROPY);
      localStorage.removeItem(KEY_LOCAL_ROOT_SEED);
      localStorage.removeItem(KEY_ONBOARDING);
      state.onboarding = { completedSessions: 0, protected: false, promptDismissed: false };
      state.activeSession = null;
      document.getElementById("restore-success-banner").classList.add("hidden");
      await ensureFirstLaunchIdentity();
      renderWorldScreen();
      showToast("Local app data cleared. Click Restore Identity to recover your previous DID.");
    });

    document.getElementById("btn-restore-passkey").addEventListener("click", async () => {
      const errEl = document.getElementById("restore-error-msg");
      errEl.textContent = "";
      try {
        const raw = localStorage.getItem(KEY_OS_PASSKEY_CLOUD);
        if (!raw) {
          throw new Error(
            "No passkey backup was found on this device. Try your 24-word phrase or .lpvault file."
          );
        }
        const saved = JSON.parse(raw);
        const restored = await C.decryptWithPasskeyPrf(
          saved.envelope,
          C.fromBase64Url(saved.prf_b64)
        );
        await commitRestoredIdentity(restored, "OS Passkey (lpvault/v1)");
      } catch (err) {
        errEl.textContent = err.message;
      }
    });

    document.getElementById("btn-restore-phrase").addEventListener("click", async () => {
      const errEl = document.getElementById("restore-error-msg");
      errEl.textContent = "";
      try {
        const phrase = document.getElementById("input-restore-phrase").value;
        const restored = await C.restoreIdentityFromRecoveryPhrase(phrase);
        await commitRestoredIdentity(restored, "24-Word BIP-39 Recovery Phrase");
      } catch (err) {
        errEl.textContent = err.message;
      }
    });

    document.getElementById("input-restore-file").addEventListener("change", async (ev) => {
      const file = ev.target.files && ev.target.files[0];
      if (!file) return;
      const bytes = new Uint8Array(await file.arrayBuffer());
      if (bytes.length >= 4 && bytes[0] === 0x4c && bytes[1] === 0x50 && bytes[2] === 0x56 && bytes[3] === 0x31) {
        state.pendingUploadedVaultBytes = bytes;
        document.getElementById("input-restore-file-json").value = C.toBase64Url(bytes);
      } else {
        state.pendingUploadedVaultBytes = null;
        document.getElementById("input-restore-file-json").value = new TextDecoder().decode(bytes);
      }
    });

    document.getElementById("btn-restore-file").addEventListener("click", async () => {
      const errEl = document.getElementById("restore-error-msg");
      const btn = document.getElementById("btn-restore-file");
      errEl.textContent = "";
      try {
        btn.disabled = true;
        const rawText = document.getElementById("input-restore-file-json").value.trim();
        const pass = document.getElementById("input-restore-passphrase").value;

        // Detect deprecated legacy .lpkey.json (read-only migration mode)
        if (rawText.startsWith("{")) {
          const parsed = JSON.parse(rawText);
          if (parsed && parsed.format === C.LEGACY_RECOVERY_KIT_FORMAT) {
            const migrated = await C.importLegacyRecoveryKitFile(parsed, pass);
            await commitRestoredIdentity(
              migrated.identity,
              "Legacy .lpkey.json (Read-Only Migration)",
              migrated.migrationWarning
            );
            return;
          }
          throw new Error("Unsupported JSON recovery file. Select a valid .lpvault backup.");
        }

        const vaultBytes = state.pendingUploadedVaultBytes || C.fromBase64Url(rawText);
        const { identity } = await C.unlockVaultWithPassphrase(vaultBytes, pass);
        await commitRestoredIdentity(identity, "Encrypted lpvault/v1 Vault");
      } catch (err) {
        errEl.textContent = err.message || "Could not unlock that recovery vault.";
      } finally {
        btn.disabled = false;
      }
    });
  }

  async function init() {
    loadOnboarding();
    bindEvents();
    await ensureFirstLaunchIdentity();

    // Auto-join if opened with a signed deep-link fragment (#<compact>)
    if (window.location.hash && window.location.hash.length > 1) {
      await joinFromInput(window.location.href);
    }
  }

  init();
})();
