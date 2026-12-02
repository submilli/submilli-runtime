// Anonymous playback analytics for the four public watch pages.
(() => {
  const video = document.querySelector("video[data-film]");
  const sdk = window.posthog;
  const host = "submilli-videos.onrender.com";
  if (!video || location.hostname !== host || !sdk) return;
  const {filmId, film: slug, theme, revision} = video.dataset;
  if (!["submilli-overview", "submilli-introduction"].includes(filmId)
      || !["dark", "light"].includes(theme) || slug !== filmId + "-" + theme
      || !/^\d+$/.test(revision)) return;

  function read(store, key) {
    try { return window[store].getItem(key); } catch { return null; }
  }
  function write(store, key, value) {
    try { window[store].setItem(key, value); } catch {}
  }
  const url = new URL(location.href);
  const consentKey = "submilli.analytics-consent.v1";
  const testKey = "submilli.video-analytics-test.v1";
  const teamKey = "submilli.video-internal.v1";
  if (url.searchParams.get("analytics") === "off") {
    write("localStorage", consentKey, "denied");
    document.cookie = "submilli_analytics_consent=denied; Max-Age=31536000; Path=/; Secure; SameSite=Lax";
  }
  if (read("localStorage", consentKey) === "denied"
      || /(?:^|;\s*)submilli_analytics_consent=denied(?:;|$)/.test(document.cookie)
      || navigator.globalPrivacyControl === true || navigator.doNotTrack === "1") return;
  if (/^(1|true)$/.test(url.searchParams.get("analytics_test") || "")
      || ["e2e", "deployment_verification", "verification", "funnel_test", "utm_e2e"].some(
        marker => [...url.searchParams].some(([key, value]) => key.startsWith("utm_") && value.toLowerCase() === marker))) {
    write("sessionStorage", testKey, "1");
  }
  if (url.searchParams.get("team") === "submilli") write("localStorage", teamKey, "1");
  const isTest = /^(1|true)$/.test(url.searchParams.get("analytics_test") || "") || read("sessionStorage", testKey) === "1";
  const isInternal = url.searchParams.get("team") === "submilli" || read("localStorage", teamKey) === "1";
  // A recorder can observe the browser's address independently of analytics properties.
  if (url.search || url.hash) history.replaceState(history.state, "", url.pathname);
  let watchId = crypto.randomUUID();
  function context() {
    return {schema_version: 1, film_id: filmId, film_slug: slug, theme, revision,
      watch_session_id: watchId, is_test: isTest, is_internal: isInternal};
  }
  function scrub(event) {
    if (!event) return event;
    const props = event.properties || (event.properties = {});
    for (const field of ["$current_url", "$referrer", "$initial_current_url", "$initial_referrer"]) {
      if (!props[field]) continue;
      try {
        const parsed = new URL(props[field]);
        props[field] = field.includes("referrer") ? parsed.origin : parsed.origin + parsed.pathname;
      } catch { delete props[field]; }
    }
    Object.assign(props, context());
    return event;
  }
  const sdkConfig = {
    api_host: "https://us.i.posthog.com", ui_host: "https://us.posthog.com",
    autocapture: false, capture_pageview: false, capture_pageleave: false,
    save_campaign_params: false, save_referrer: false, person_profiles: "identified_only",
    disable_surveys: true, capture_exceptions: false, enable_recording_console_log: false,
    session_recording: {maskAllInputs: true, recordHeaders: false, recordBody: false, maskTextSelector: "input, textarea, [contenteditable=true]"},
    before_send: scrub,
    loaded(client) {
      if (client.has_opted_out_capturing()) return;
      client.register(context());
      client.capture("$pageview", {page_path: location.pathname});
    }
  };
  sdk.init("phc_tpheaMszUN2fzdeYg2YjwNBcMWCuxS9RdAMcUo5eJhj6", sdkConfig);
  window.addEventListener("storage", event => {
    if (event.key === consentKey && event.newValue === "denied") {
      sdk.stopSessionRecording();
      sdk.opt_out_capturing();
    }
  });

  let ranges = [], lastMedia = null, lastWall = 0, running = false, started = false, ended = false;
  let nextMilestone = 0;
  const milestones = [25, 50, 75];
  function addRange(from, to) {
    ranges.push([from, to]);
    ranges.sort((a, b) => a[0] - b[0]);
    const merged = [];
    for (const r of ranges) {
      const prev = merged[merged.length - 1];
      if (prev && r[0] <= prev[1]) prev[1] = Math.max(prev[1], r[1]);
      else merged.push(r);
    }
    ranges = merged;
  }
  function watched() { return ranges.reduce((total, [a, b]) => total + b - a, 0); }
  function emit(name, seconds, milestone) {
    if (sdk.has_opted_out_capturing()) return;
    const props = {...context(), watched_seconds: Math.round(seconds * 10) / 10,
      duration_seconds: Math.round(video.duration * 10) / 10};
    if (milestone !== undefined) props.milestone = milestone;
    sdk.capture(name, props);
  }
  function sample() {
    if (!running || video.seeking || !Number.isFinite(video.duration) || video.duration <= 0) return;
    const now = performance.now(), at = Math.min(video.currentTime, video.duration);
    if (lastMedia !== null) {
      const delta = at - lastMedia, allowed = (now - lastWall) / 1000 * video.playbackRate + 0.25;
      if (delta > 0 && delta <= allowed) addRange(lastMedia, at);
    }
    lastMedia = at;
    lastWall = now;
    const sec = watched();
    if (!started && sec >= Math.min(0.2, video.duration / 10)) {
      started = true;
      emit("film_play_started", sec);
    }
    while (started && nextMilestone < milestones.length && sec / video.duration * 100 >= milestones[nextMilestone]) {
      emit("film_progress", sec, milestones[nextMilestone++]);
    }
  }
  function begin() {
    if (ended) {
      watchId = crypto.randomUUID();
      sdk.register(context());
      ranges = []; started = false; ended = false; nextMilestone = 0;
    }
    running = !video.paused && !video.seeking;
    lastMedia = video.currentTime;
    lastWall = performance.now();
  }
  video.addEventListener("playing", begin);
  video.addEventListener("timeupdate", sample);
  video.addEventListener("seeking", () => { running = false; lastMedia = null; });
  video.addEventListener("seeked", () => { if (!video.paused) begin(); });
  for (const name of ["waiting", "pause"]) {
    video.addEventListener(name, () => { sample(); running = false; lastMedia = null; });
  }
  video.addEventListener("ended", () => {
    sample();
    if (!ended && started && watched() >= 0.9 * video.duration) emit("film_completed", watched());
    ended = true; running = false; lastMedia = null;
  });
  if (!video.paused && !video.ended) begin();
})();
