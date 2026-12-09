"use strict";
(() => {
  const $ = (sel, root = document) => root.querySelector(sel);
  const main = $("#main");
  const PROVIDERS = [
    ["all", "All sources"], ["moviebox", "MovieBox"], ["fourkhdhub", "4KHDHub"],
    ["bdix_circleftp", "CircleFTP"], ["bdix_dhakaflix", "DhakaFlix"],
  ];

  function h(tag, props = {}, ...kids) {
    const el = document.createElement(tag);
    for (const [k, v] of Object.entries(props || {})) {
      if (v == null || v === false) continue;
      if (k === "class") el.className = v;
      else if (k === "text") el.textContent = v;
      else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
      else if (v === true) el.setAttribute(k, "");
      else el.setAttribute(k, v);
    }
    for (const kid of kids.flat()) {
      if (kid == null || kid === false) continue;
      el.append(kid.nodeType ? kid : document.createTextNode(String(kid)));
    }
    return el;
  }

  const store = {
    get(k, d) { try { const v = localStorage.getItem(k); return v == null ? d : JSON.parse(v); } catch { return d; } },
    set(k, v) { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* private mode */ } },
  };

  async function api(path, opts) {
    let res;
    try { res = await fetch(path, opts); } catch { throw new Error("Can't reach the server. Is it still running?"); }
    let data = null;
    try { data = await res.json(); } catch { /* not json */ }
    if (!res.ok) throw new Error((data && data.error) || `Request failed (${res.status})`);
    return data;
  }
  const post = (path, body) => api(path, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });

  let toastTimer;
  function toast(msg) {
    const t = $("#toast");
    t.textContent = msg; t.classList.add("show");
    clearTimeout(toastTimer); toastTimer = setTimeout(() => t.classList.remove("show"), 3200);
  }

  const loading = (text = "Loading…") => h("div", { class: "state", role: "status" }, h("div", { class: "spinner" }), text);
  const failure = (err, retry) => h("div", { class: "state", role: "alert" }, err.message || String(err),
    retry && h("div", {}, h("button", { class: "btn", onclick: retry }, "Try again")));
  const empty = (text) => h("div", { class: "state" }, text);

  const hrefFor = (c) => `#/title/${encodeURIComponent(c.provider)}/${encodeURIComponent(c.id)}`;

  function card(c, extra) {
    const poster = h("div", { class: "poster" });
    if (c.cover) {
      const img = h("img", { src: c.cover, alt: "", loading: "lazy", decoding: "async", referrerpolicy: "no-referrer" });
      img.addEventListener("error", () => { img.remove(); poster.append(h("div", { class: "ph", text: c.title })); });
      poster.append(img);
    } else poster.append(h("div", { class: "ph", text: c.title }));
    if (extra && extra.pct != null) poster.append(h("div", { class: "bar" }, h("i", { style: `width:${extra.pct}%` })));
    const sub = [c.year, c.stype === 2 ? "Series" : null, extra && extra.label].filter(Boolean).join(" · ");
    return h("a", { class: "card", href: extra && extra.href || hrefFor(c) }, poster,
      h("div", { class: "t", text: c.title }), sub && h("div", { class: "s", text: sub }));
  }

  function setTab(name) {
    document.querySelectorAll(".tabs a").forEach((a) => {
      if (a.dataset.tab === name) a.setAttribute("aria-current", "page"); else a.removeAttribute("aria-current");
    });
  }

  function show(...nodes) { main.replaceChildren(...nodes); }

  // ---- views --------------------------------------------------------------
  const shelfSection = (s) => h("section", { class: "shelf" }, h("h2", { text: s.title }), h("div", { class: "row" }, s.items.map((c) => card(c))));
  const noticeBar = (text, retryLabel, retry) => h("div", { class: "notice", role: "status" }, h("span", { text }), retry && h("button", { class: "btn", onclick: retry }, retryLabel));

  function continueCard(i, refresh) {
    const pct = i.duration ? Math.min(100, Math.round((i.progress / i.duration) * 100)) : null;
    const label = i.stype === 2 ? `S${i.season} E${i.episode}` : null;
    const remove = h("button", { class: "remove", "aria-label": `Remove ${i.title} from Continue watching`, onclick: async () => {
      try {
        await post("/api/history/remove", { provider: i.provider, id: i.id, season: i.season, episode: i.episode });
        toast("Removed from Continue watching"); refresh();
      } catch (e) { toast(e.message); }
    } }, "✕");
    return h("div", { class: "card-wrap" }, card(i, { pct, label }), remove);
  }

  async function viewHome() {
    setTab("home"); document.title = "MovieBox";
    show(loading());
    const [home, hist] = await Promise.allSettled([api("/api/home"), api("/api/history")]);
    const nodes = [];
    if (hist.status === "fulfilled" && hist.value.items.length) {
      nodes.push(h("section", { class: "shelf" }, h("h2", { text: "Continue watching" }),
        h("div", { class: "row" }, hist.value.items.map((i) => continueCard(i, viewHome)))));
    }
    if (home.status === "fulfilled") {
      if (home.value.notice) nodes.push(noticeBar(home.value.notice, "Try MovieBox again", viewHome));
      for (const s of home.value.shelves) nodes.push(shelfSection(s));
      if (!home.value.shelves.length) nodes.push(empty("Nothing to show yet."));
    } else nodes.push(failure(home.reason, viewHome));
    show(...nodes);
  }

  async function viewAnime() {
    setTab("anime"); document.title = "Anime · MovieBox";
    show(loading());
    try {
      const r = await api("/api/anime");
      show(h("h1", { text: "Trending anime" }),
        r.notice && noticeBar(r.notice, "Refresh", viewAnime),
        ...r.shelves.map(shelfSection),
        h("p", { class: "muted" }, "Looking for something specific? ",
          h("a", { href: "#/search?q=anime&p=all", style: "text-decoration:underline" }, "Search all sources for anime")));
    } catch (e) {
      const err = failure(e, viewAnime);
      err.append(h("div", {}, h("a", { class: "btn", href: "#/search?q=anime&p=all" }, "Search for anime instead")));
      show(h("h1", { text: "Trending anime" }), err);
    }
  }

  function viewSearch(params) {
    setTab("search"); document.title = "Search · MovieBox";
    const q = params.get("q") || "";
    const provider = params.get("p") || store.get("provider", "all");
    const input = h("input", { type: "search", name: "q", value: q, placeholder: "Search movies and shows", "aria-label": "Search", enterkeyhint: "search", autocomplete: "off", autocapitalize: "off" });
    const select = h("select", { "aria-label": "Source" }, PROVIDERS.map(([v, l]) => h("option", { value: v, selected: v === provider }, l)));
    const results = h("div", { "aria-live": "polite" });
    const form = h("form", { class: "searchbar", role: "search", onsubmit: (e) => {
      e.preventDefault(); store.set("provider", select.value);
      location.hash = `#/search?q=${encodeURIComponent(input.value.trim())}&p=${select.value}`;
    } }, input, select, h("button", { class: "btn primary", type: "submit" }, "Search"));
    show(form, results);
    if (!q) { results.append(empty("Type a title to search.")); input.focus(); return; }
    results.append(loading("Searching…"));
    api(`/api/search?q=${encodeURIComponent(q)}&provider=${encodeURIComponent(provider)}`).then((r) => {
      if (r.groups) {   // every source at once: a section each, with that source's own error if it failed
        const nodes = [];
        for (const g of r.groups) {
          if (g.items.length) nodes.push(h("section", { class: "shelf" }, h("h2", { text: `${g.label} · ${g.items.length}` }), h("div", { class: "grid" }, g.items.map((c) => card(c)))));
          else if (g.error) nodes.push(noticeBar(`${g.label}: ${g.error}`));
        }
        if (!r.groups.some((g) => g.items.length)) nodes.unshift(empty(`No results for “${q}”.`));
        results.replaceChildren(...nodes);
        return;
      }
      results.replaceChildren(r.items.length ? h("div", { class: "grid" }, r.items.map((c) => card(c))) : empty(`No results for “${q}”.`));
    }).catch((e) => {
      const err = failure(e, () => viewSearch(params));
      if (provider === "moviebox") {
        err.append(h("div", {}, h("button", { class: "btn", onclick: () => { store.set("provider", "all"); location.hash = `#/search?q=${encodeURIComponent(q)}&p=all`; } }, "Search all sources instead")));
      }
      results.replaceChildren(err);
    });
  }

  async function viewFavorites() {
    setTab("favorites"); document.title = "Favorites · MovieBox";
    show(loading());
    try {
      const r = await api("/api/favorites");
      show(h("h1", { text: "Favorites" }), r.items.length
        ? h("div", { class: "grid" }, r.items.map((c) => card(c)))
        : empty("No favorites yet. Open a title and tap the star."));
    } catch (e) { show(failure(e, viewFavorites)); }
  }

  const progressKey = (p, id, s, e) => `${p}|${id}|${s}|${e}`;

  async function viewDetails(provider, id) {
    setTab(""); show(loading());
    let d;
    try { d = await api(`/api/details?provider=${encodeURIComponent(provider)}&id=${encodeURIComponent(id)}`); }
    catch (e) { show(failure(e, () => viewDetails(provider, id))); return; }
    document.title = `${d.title} · MovieBox`;
    const isSeries = d.seasons.length > 0;
    let season = d.seasons[0] ? d.seasons[0].season : 0;
    const resume = store.get("last:" + provider + "|" + id, null);
    if (resume && d.seasons.some((s) => s.season === resume.season)) season = resume.season;

    const favBtn = h("button", { class: "btn", "aria-pressed": String(!!d.favorite), onclick: async () => {
      favBtn.disabled = true;
      try {
        const r = await post("/api/favorites/toggle", { provider: d.provider, id: d.id, title: d.title, cover: d.cover, stype: d.stype, year: d.year });
        favBtn.setAttribute("aria-pressed", String(r.favorite));
        favBtn.textContent = r.favorite ? "★ Favorited" : "☆ Favorite";
        toast(r.favorite ? "Added to favorites" : "Removed from favorites");
      } catch (e) { toast(e.message); }
      favBtn.disabled = false;
    } }, d.favorite ? "★ Favorited" : "☆ Favorite");

    const poster = card(d).firstChild;
    let watched = new Set((d.watched || []).map(([s, e]) => `${s}:${e}`));
    const cardInfo = { provider: d.provider, id: d.id, title: d.title, cover: d.cover, stype: d.stype, year: d.year };
    async function setWatched(pairs, value) {
      try {
        const r = await post("/api/watched", { ...cardInfo, episodes: pairs, watched: value });
        watched = new Set(r.watched.map(([s, e]) => `${s}:${e}`));
        if (isSeries) { drawEps(); drawSeasonBtn(); } else drawMovieBtn();
        toast(value ? "Marked watched" : "Marked unwatched");
      } catch (e) { toast(e.message); }
    }
    const epsBox = h("div", { class: "eps", role: "group", "aria-label": "Episodes" });
    const seasonSel = h("select", { "aria-label": "Season", onchange: () => { season = Number(seasonSel.value); drawEps(); drawSeasonBtn(); } },
      d.seasons.map((s) => h("option", { value: s.season, selected: s.season === season }, `Season ${s.season}`)));
    function drawEps() {
      const cur = d.seasons.find((s) => s.season === season);
      epsBox.replaceChildren(...(cur ? cur.episodes : []).map((n) => {
        const last = resume && resume.season === season && resume.episode === n;
        const done = watched.has(`${season}:${n}`);
        // A long press (or right click) toggles watched; a tap plays.
        let timer = null, longPressed = false;
        const btn = h("button", { class: "ep" + (done ? " watched" : ""), "aria-current": last ? "true" : null,
          "aria-label": `Episode ${n}${done ? ", watched" : ""}`,
          onclick: () => { if (longPressed) { longPressed = false; return; } startPlayback(d, season, n); },
          onpointerdown: () => { longPressed = false; timer = setTimeout(() => { longPressed = true; setWatched([[season, n]], !done); }, 550); },
          onpointerup: () => clearTimeout(timer), onpointerleave: () => clearTimeout(timer), onpointercancel: () => clearTimeout(timer),
          oncontextmenu: (e) => { e.preventDefault(); setWatched([[season, n]], !done); } },
          String(n), done ? h("span", { class: "tick", "aria-hidden": "true" }, "✓") : null);
        return btn;
      }));
    }
    const seasonBtn = h("button", { class: "btn" });
    function drawSeasonBtn() {
      const cur = d.seasons.find((s) => s.season === season);
      const all = !!cur && cur.episodes.length > 0 && cur.episodes.every((n) => watched.has(`${season}:${n}`));
      seasonBtn.textContent = all ? "Mark season unwatched" : "Mark season watched";
      seasonBtn.onclick = () => setWatched(cur.episodes.map((n) => [season, n]), !all);
    }
    const movieBtn = h("button", { class: "btn" });
    function drawMovieBtn() {
      const done = watched.has("0:1");
      movieBtn.textContent = done ? "✓ Watched" : "Mark watched";
      movieBtn.setAttribute("aria-pressed", String(done));
      movieBtn.onclick = () => setWatched([[0, 1]], !done);
    }
    if (isSeries) { drawEps(); drawSeasonBtn(); } else drawMovieBtn();

    show(h("div", { class: "details" }, poster, h("div", {},
      h("h1", { text: d.title }),
      h("div", { class: "meta" }, [d.year, d.stype === 2 ? "Series" : "Movie", d.rating && `★ ${d.rating}`, ...(d.genres || []).slice(0, 4)].filter(Boolean).map((t) => h("span", { class: "pill", text: t }))),
      h("div", { class: "actions" },
        !isSeries && h("button", { class: "btn primary", onclick: () => startPlayback(d, 0, 0) }, "▶ Play"),
        favBtn, !isSeries && movieBtn),
      d.overview && h("p", { text: d.overview }),
      isSeries && h("div", {}, h("h2", { text: "Episodes" }), h("div", { class: "actions" }, seasonSel, seasonBtn), epsBox,
        h("p", { class: "muted", text: "Tap an episode to play it. Press and hold to mark it watched." })))));
  }

  // ---- playback -----------------------------------------------------------
  const sheetEl = $("#sheet");
  let sheetReturn = null;
  const playerOpen = () => !$("#player").hidden;

  function closeSheet() {
    sheetEl.hidden = true; sheetEl.replaceChildren();
    if (sheetReturn && sheetReturn.isConnected) sheetReturn.focus();
    sheetReturn = null;
  }
  // While playing, the sheet lives inside the player so it stays visible in full screen.
  function openSheet(title, ...body) {
    sheetReturn = document.activeElement;
    (playerOpen() ? $("#player") : document.body).append(sheetEl);
    const panel = h("div", { class: "panel" }, h("h2", { id: "sheet-title", text: title }), ...body,
      h("button", { class: "btn", style: "width:100%", onclick: closeSheet }, "Close"));
    sheetEl.replaceChildren(panel); sheetEl.hidden = false;
    sheetEl.onclick = (e) => { if (e.target === sheetEl) closeSheet(); };
    const first = panel.querySelector("button"); first && first.focus();
    return panel;
  }

  const fmtSize = (b) => { const n = Number(b); if (!n) return ""; return n >= 1e9 ? (n / 1e9).toFixed(2) + " GB" : Math.round(n / 1e6) + " MB"; };
  const isEnglish = (o) => !o.language || /\b(english|eng|en)\b/i.test(o.language);
  const isEnglishLabel = (l) => /\b(english|eng|en)\b/i.test(l || "");
  // English first (or unlabelled, which is usually the original), then best quality.
  const sortOpts = (opts) => [...opts].sort((a, b) => (isEnglish(b) - isEnglish(a)) || (b.resolution - a.resolution));
  function closestTo(opts, res) { return opts.reduce((best, o) => (Math.abs(o.resolution - res) < Math.abs(best.resolution - res) ? o : best), opts[0]); }

  async function startPlayback(d, season, episode, { auto = false } = {}) {
    let options;
    const q = new URLSearchParams({ provider: d.provider, id: d.id, season, episode });
    if (!auto) openSheet("Finding sources…", loading("Looking for streams…"));
    try { options = (await api(`/api/streams?${q}`)).options; }
    catch (e) { if (!auto) closeSheet(); toast(e.message); return; }
    if (!options.length) { if (!auto) closeSheet(); toast("No sources found."); return; }
    const sorted = sortOpts(options);
    const pref = store.get("res", 0);
    const pool = sorted.some(isEnglish) ? sorted.filter(isEnglish) : sorted;
    if (auto && pref) { closeSheet(); return play(d, season, episode, closestTo(pool, pref)); }
    if (sorted.length === 1) { closeSheet(); return play(d, season, episode, sorted[0]); }
    closeSheet();
    openSheet("Choose quality", ...sorted.map((o) => h("button", { class: "opt", onclick: () => { closeSheet(); store.set("res", o.resolution); play(d, season, episode, o); } },
      h("span", {}, h("b", { text: o.resolution ? `${o.resolution}p` : "Auto" }), o.filename && h("small", { text: o.filename })),
      h("span", { class: "muted", text: [o.language, fmtSize(o.size)].filter(Boolean).join(" · ") }))));
  }

  let active = null;

  // -- subtitles: tracks from the provider and from inside the file share one menu
  function addTrack(state, { label, url, lang }) {
    if (state.tracks.some((t) => t.label === label)) return;
    const el = h("track", { kind: "subtitles", label, srclang: lang || "und", src: url });
    state.video.append(el);
    state.tracks.push({ label, el, offset: 0 });
    chooseDefaultSubtitle(state);
  }

  function setSubtitle(state, label) {      // label === null turns subtitles off
    state.shown = label;
    enforceSubtitle(state);
    if (!state.enforcing) {
      // Browsers may auto-enable a track on their own (language matching); keep ours in charge.
      state.enforcing = true;
      state.video.textTracks.addEventListener("change", () => enforceSubtitle(state));
    }
  }

  function enforceSubtitle(state) {
    for (const t of state.tracks) {
      const want = t.label === state.shown ? "showing" : "disabled";
      if (t.el.track.mode !== want) t.el.track.mode = want;
    }
  }

  function chooseDefaultSubtitle(state) {
    if (state.userPicked) return;
    const pref = store.get("subPref", null);
    if (pref === "off") return setSubtitle(state, null);
    const match = state.tracks.find((t) => t.label === pref) || state.tracks.find((t) => isEnglishLabel(t.label));
    setSubtitle(state, match ? match.label : null);
  }

  function shiftSubtitle(state, delta) {
    const t = state.tracks.find((x) => x.label === state.shown);
    if (!t || !t.el.track.cues) return false;
    for (const cue of Array.from(t.el.track.cues)) { cue.startTime += delta; cue.endTime += delta; }
    t.offset += delta;
    return true;
  }

  function subtitleMenu(state) {
    const pick = (label) => { state.userPicked = true; store.set("subPref", label === null ? "off" : label); setSubtitle(state, label); closeSheet(); };
    const row = (label, text) => h("button", { class: "opt", "aria-pressed": String(state.shown === label), onclick: () => pick(label) },
      h("span", { text }), state.shown === label ? h("b", { text: "✓" }) : null);
    const cur = state.tracks.find((t) => t.label === state.shown);
    const readout = h("span", { class: "muted", text: cur ? `Timing ${cur.offset >= 0 ? "+" : ""}${cur.offset.toFixed(1)}s` : "" });
    const nudge = (delta) => h("button", { class: "btn", onclick: () => { if (shiftSubtitle(state, delta)) { const c = state.tracks.find((t) => t.label === state.shown); readout.textContent = `Timing ${c.offset >= 0 ? "+" : ""}${c.offset.toFixed(1)}s`; } else toast("Start the subtitles first"); } }, `${delta > 0 ? "+" : "−"}0.5s`);
    const body = [row(null, "Off"), ...state.tracks.map((t) => row(t.label, t.label))];
    if (state.subsLoading) body.push(h("p", { class: "muted", text: "Loading subtitles from the file…" }));
    if (!state.tracks.length && !state.subsLoading) body.push(h("p", { class: "muted", text: "No subtitles available for this title." }));
    body.push(h("div", { class: "actions" }, nudge(-0.5), readout, nudge(0.5)));
    openSheet("Subtitles", ...body);
  }

  function audioMenu(state, conv, d, season, episode, option) {
    const rows = conv.audio.map((t) => h("button", { class: "opt", "aria-pressed": String(t.index === state.audio), onclick: () => {
      closeSheet();
      if (t.index === state.audio) return;
      const at = state.video.currentTime || 0;
      stopSession(state.session);
      play(d, season, episode, option, { transcode: true, audio: t.index, startAt: at });
    } }, h("span", { text: t.label }), t.index === state.audio ? h("b", { text: "✓" }) : null));
    openSheet("Audio", ...rows, h("p", { class: "muted", text: "Switching restarts the video from this spot." }));
  }

  async function pollEmbeddedSubs(state) {
    state.subsLoading = true;
    for (let i = 0; i < 400 && active === state; i++) {
      try {
        const r = await api(`/api/session?session=${encodeURIComponent(state.session)}`);
        if (r.done) { r.subs.forEach((t) => addTrack(state, t)); break; }
      } catch { break; }
      await new Promise((ok) => setTimeout(ok, 3000));
    }
    state.subsLoading = false;
  }

  async function play(d, season, episode, option, { transcode = false, audio = null, startAt = 0 } = {}) {
    const root = $("#player");
    document.body.append(sheetEl); closeSheet();
    root.hidden = false; document.body.style.overflow = "hidden";
    const msg = h("div", { class: "msg", role: "status" }, h("div", {}, h("div", { class: "spinner" }), transcode ? "Converting for this device… this can take up to a minute" : "Preparing stream…"));
    const title = h("div", { class: "title", text: d.stype === 2 ? `${d.title} · S${season} E${episode}` : d.title });
    const back = h("button", { class: "btn", "aria-label": "Close player", onclick: () => closePlayer() }, "← Back");
    const ccBtn = h("button", { class: "btn", "aria-label": "Subtitles", onclick: () => subtitleMenu(state) }, "CC");
    const audioBtn = h("button", { class: "btn", "aria-label": "Audio track", hidden: true }, "Audio");
    const fsBtn = h("button", { class: "btn", "aria-label": "Full screen", onclick: () => toggleFullscreen(root, video) }, "⛶");
    const bar = h("div", { class: "pbar" }, back, title, ccBtn, audioBtn, fsBtn);
    const video = h("video", { controls: true, playsinline: true, autoplay: true, preload: "auto" });
    root.replaceChildren(video, bar, msg);
    back.focus();
    const state = { d, season, episode, video, lastSave: 0, ended: false, idle: 0, session: null, tracks: [], shown: null, userPicked: false, subsLoading: false, audio: null };
    active = state;
    let src;
    try {
      src = await post("/api/play", { provider: d.provider, id: d.id, season, episode, index: option.index, transcode, audio, start_at: startAt });
    } catch (e) { showPlayerError(msg, e.message, () => play(d, season, episode, option, { transcode, audio, startAt })); return; }
    state.session = src.session;
    if (active !== state) { stopSession(src.session); return; }
    const conv = src.conversion || null;
    state.audio = conv ? conv.selected_audio : null;
    const hlsOk = !src.converted || !!video.canPlayType("application/vnd.apple.mpegurl");
    if (!hlsOk) { showPlayerError(msg, "This file needs conversion, which this browser can't play. Use Safari on the iPad or Mac.", () => closePlayer()); return; }

    if (conv && conv.audio.length > 1) { audioBtn.hidden = false; audioBtn.onclick = () => audioMenu(state, conv, d, season, episode, option); }
    if (conv && conv.encoder) toast(`Converting with ${conv.encoder}`);
    (src.subtitles || []).forEach((t) => addTrack(state, t));
    if (conv && conv.has_subs) pollEmbeddedSubs(state);

    // Resume where you left off. Converted files can do this when seekable.
    const hist = await api("/api/history").catch(() => ({ items: [] }));
    const prior = hist.items.find((i) => progressKey(i.provider, i.id, i.season, i.episode) === progressKey(d.provider, d.id, d.stype === 2 ? season : 0, d.stype === 2 ? episode : 1));
    const canSeek = !src.converted || (conv && conv.seekable);
    const target = startAt > 0 ? startAt : (prior && canSeek && prior.progress > 30 ? prior.progress : 0);
    video.addEventListener("loadedmetadata", () => { if (target && (!video.duration || target < video.duration * 0.9)) video.currentTime = target; }, { once: true });
    video.addEventListener("playing", () => msg.remove());
    video.addEventListener("error", () => {
      if (!src.converted) { stopSession(state.session); return play(d, season, episode, option, { transcode: true }); }
      showPlayerError(msg, "This file couldn't be played, even after converting.", () => closePlayer());
    });
    video.addEventListener("timeupdate", () => { if (Date.now() - state.lastSave > 15000) save(state); });
    video.addEventListener("pause", () => save(state));
    video.addEventListener("ended", () => { state.ended = true; save(state); nextEpisode(state, option); });
    ["pointermove", "pointerdown", "keydown"].forEach((ev) => root.addEventListener(ev, () => wake(bar, state)));
    wake(bar, state);
    store.set("last:" + d.provider + "|" + d.id, { season, episode });
    video.src = src.url;
    video.play().catch(() => { msg.replaceChildren(h("div", {}, "Tap play to start")); setTimeout(() => msg.remove(), 2500); });
  }

  function showPlayerError(msg, text, retry) {
    msg.replaceChildren(h("div", {}, h("p", { text }), h("button", { class: "btn primary", onclick: retry }, "OK")));
    if (!msg.isConnected) $("#player").append(msg);
  }

  function toggleFullscreen(root, video) {
    const doc = document;
    if (doc.fullscreenElement || doc.webkitFullscreenElement) { (doc.exitFullscreen || doc.webkitExitFullscreen).call(doc); return; }
    const fallback = () => { if (video.webkitEnterFullscreen) video.webkitEnterFullscreen(); else toast("Full screen isn't available here"); };
    if (root.requestFullscreen) root.requestFullscreen().catch(fallback);
    else if (root.webkitRequestFullscreen) root.webkitRequestFullscreen();
    else fallback();
  }

  function wake(bar, state) {
    bar.classList.remove("idle"); clearTimeout(state.idle);
    state.idle = setTimeout(() => { if (!state.video.paused && sheetEl.hidden) bar.classList.add("idle"); }, 4000);
  }

  function save(state) {
    const v = state.video; state.lastSave = Date.now();
    if (!v.currentTime || v.currentTime < 5) return;
    const d = state.d;
    post("/api/progress", {
      provider: d.provider, id: d.id, title: d.title, cover: d.cover, stype: d.stype, year: d.year,
      season: d.stype === 2 ? state.season : 0, episode: d.stype === 2 ? state.episode : 1,
      progress: Math.floor(state.ended && v.duration ? v.duration : v.currentTime), duration: v.duration ? Math.floor(v.duration) : null,
    }).catch(() => {});
  }

  function stopSession(id) { if (id) fetch("/api/stop", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ session: id }), keepalive: true }).catch(() => {}); }

  function closePlayer() {
    const root = $("#player");
    if (document.fullscreenElement || document.webkitFullscreenElement) (document.exitFullscreen || document.webkitExitFullscreen).call(document);
    document.body.append(sheetEl); closeSheet();
    if (active) { save(active); stopSession(active.session); clearTimeout(active.idle); active.video.pause(); active.video.removeAttribute("src"); active.video.load(); active = null; }
    root.hidden = true; root.replaceChildren(); document.body.style.overflow = "";
  }

  function nextEpisode(state, option) {
    const { d, season, episode } = state;
    if (d.stype !== 2) return;
    const cur = d.seasons.find((s) => s.season === season);
    let next = null;
    if (cur) {
      const i = cur.episodes.indexOf(episode);
      if (i >= 0 && i + 1 < cur.episodes.length) next = [season, cur.episodes[i + 1]];
      else { const ns = d.seasons[d.seasons.indexOf(cur) + 1]; if (ns && ns.episodes.length) next = [ns.season, ns.episodes[0]]; }
    }
    if (!next) return;
    const msg = h("div", { class: "msg" }, h("div", {}, h("p", { text: `Up next: S${next[0]} E${next[1]}` }),
      h("button", { class: "btn primary", onclick: () => { closePlayer(); startPlayback(d, next[0], next[1], { auto: true }); } }, "Play next"),
      " ", h("button", { class: "btn", onclick: () => closePlayer() }, "Close")));
    $("#player").append(msg);
  }

  // ---- router -------------------------------------------------------------
  function route() {
    closePlayer(); closeSheet();
    const raw = location.hash.slice(1) || "/";
    const [path, query] = raw.split("?");
    const params = new URLSearchParams(query || "");
    const parts = path.split("/").filter(Boolean).map(decodeURIComponent);
    window.scrollTo(0, 0);
    if (parts[0] === "search") viewSearch(params);
    else if (parts[0] === "anime") viewAnime();
    else if (parts[0] === "favorites") viewFavorites();
    else if (parts[0] === "title" && parts.length >= 3) viewDetails(parts[1], parts.slice(2).join("/"));
    else viewHome();
    main.focus({ preventScroll: true });
  }
  window.addEventListener("hashchange", route);
  document.addEventListener("keydown", (e) => { if (e.key === "Escape") { if (!$("#sheet").hidden) closeSheet(); else if (!$("#player").hidden) closePlayer(); } });
  window.addEventListener("pagehide", () => { if (active) { save(active); stopSession(active.session); } });
  route();
})();
