/* csfmt site: tabs, copy buttons, the terminal race, chart controls. Vanilla, no dependencies. */
(function () {
  "use strict";
  var reduce = window.matchMedia("(prefers-reduced-motion: reduce)");
  var $ = function (sel, root) { return (root || document).querySelector(sel); };
  var $$ = function (sel, root) { return Array.prototype.slice.call((root || document).querySelectorAll(sel)); };

  /* ---------- tablists (roving tabindex, arrow keys) ---------- */
  function tablist(list, onSelect) {
    var tabs = $$("[role=tab]", list);
    function select(tab, focus) {
      tabs.forEach(function (t) {
        var on = t === tab;
        t.setAttribute("aria-selected", on ? "true" : "false");
        t.tabIndex = on ? 0 : -1;
        var panel = t.getAttribute("aria-controls");
        if (panel && document.getElementById(panel)) document.getElementById(panel).hidden = !on;
      });
      if (focus) tab.focus();
      if (onSelect) onSelect(tab);
    }
    list.addEventListener("click", function (e) {
      var t = e.target.closest("[role=tab]");
      if (t && t.getAttribute("aria-selected") !== "true") select(t);
    });
    list.addEventListener("keydown", function (e) {
      var i = tabs.indexOf(document.activeElement), n = tabs.length, j = -1;
      if (i < 0) return;
      if (e.key === "ArrowRight") j = (i + 1) % n;
      else if (e.key === "ArrowLeft") j = (i - 1 + n) % n;
      else if (e.key === "Home") j = 0;
      else if (e.key === "End") j = n - 1;
      if (j >= 0) { e.preventDefault(); select(tabs[j], true); }
    });
    return { select: select, tabs: tabs };
  }
  $$("[data-tabs]").forEach(function (l) { tablist(l); });

  /* ---------- copy buttons ---------- */
  var live = document.createElement("div");
  live.className = "vh"; live.setAttribute("aria-live", "polite");
  document.body.appendChild(live);
  function copyText(text, btn) {
    function done() {
      btn.textContent = "Copied"; btn.classList.add("ok"); live.textContent = "Copied to clipboard";
      clearTimeout(btn._t);
      btn._t = setTimeout(function () { btn.textContent = "Copy"; btn.classList.remove("ok"); live.textContent = ""; }, 1600);
    }
    if (navigator.clipboard && window.isSecureContext) {
      navigator.clipboard.writeText(text).then(done, function () { fallback(text); done(); });
    } else { fallback(text); done(); }
  }
  function fallback(text) {
    var ta = document.createElement("textarea");
    ta.value = text; ta.setAttribute("readonly", ""); ta.style.position = "fixed"; ta.style.opacity = "0";
    document.body.appendChild(ta); ta.select();
    try { document.execCommand("copy"); } catch (e) { /* nothing else to try */ }
    document.body.removeChild(ta);
  }
  document.addEventListener("click", function (e) {
    var b = e.target.closest(".copy");
    if (!b) return;
    var text;
    if (b.hasAttribute("data-copy-target")) {
      text = document.getElementById(b.getAttribute("data-copy-target")).value || document.getElementById(b.getAttribute("data-copy-target")).textContent;
    } else {
      var code = b.parentNode.querySelector("code").cloneNode(true);
      $$(".ps", code).forEach(function (p) { p.remove(); });
      text = code.textContent.replace(/\u00a0/g, " ").trim(); /* &nbsp; keeps "| sh" together on screen, not in the shell */
    }
    copyText(text, b);
  });

  /* ---------- the race ---------- */
  var race = $("#race");
  var data = JSON.parse($("#race-data").textContent);
  var DEFAULT = "Newtonsoft.Json";
  var solList = $("[data-sol]", race);
  var termD = $("[data-term=d]", race), termC = $("[data-term=c]", race);
  var clockD = $("[data-clock=d]", race), clockC = $("[data-clock=c]", race);
  var barD = $("[data-bar=d]", race), barC = $("[data-bar=c]", race);
  var ticks = $("[data-ticks]", race), result = $("[data-result]", race);
  var sdk = $("[data-sdk]", race), skipBtn = $("[data-skip]", race), replayBtn = $("[data-replay]", race);
  var cur = null, raf = 0, t0 = 0, started = false;

  data.forEach(function (s, i) {
    var b = document.createElement("button");
    b.setAttribute("role", "tab");
    b.setAttribute("aria-selected", s.n === DEFAULT ? "true" : "false");
    b.tabIndex = s.n === DEFAULT ? 0 : -1;
    b.dataset.i = i;
    b.innerHTML = esc(s.n) + " <small>" + esc(s.files) + "</small>";
    b.setAttribute("aria-label", s.n + ", " + s.files + " files");
    solList.appendChild(b);
  });
  var sols = tablist(solList, function (tab) { show(tab); load(data[+tab.dataset.i]); run(); });
  function fades() {
    var max = solList.scrollWidth - solList.clientWidth;
    solList.classList.toggle("fade-l", solList.scrollLeft > 2);
    solList.classList.toggle("fade-r", solList.scrollLeft < max - 2);
  }
  function show(tab) { /* keep the selected solution visible in the strip, without scrolling the page */
    var l = tab.offsetLeft, r = l + tab.offsetWidth, v = solList.scrollLeft, w = solList.clientWidth;
    if (l < v + 8) solList.scrollLeft = l - 8;
    else if (r > v + w - 28) solList.scrollLeft = r - w + 28;
    fades();
  }
  solList.addEventListener("scroll", fades, { passive: true });
  window.addEventListener("resize", fades);
  requestAnimationFrame(function () {
    solList.style.scrollBehavior = "auto";
    show(solList.querySelector("[aria-selected=true]"));
    solList.style.scrollBehavior = "";
  });

  function esc(s) { return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;"); }
  function dir(s) { return "~/" + s.n; }
  function fmt(ms) {
    if (ms < 1000) return Math.floor(ms) + " ms";
    return (ms / 1000).toFixed(ms < 10000 ? 2 : 1) + " s";
  }
  function line(html, cls) { return "<p" + (cls ? ' class="' + cls + '"' : "") + ">" + html + "</p>"; }
  function prompt(s) { return '<span class="pr"><span class="pd">' + esc(dir(s)) + " </span>$</span> "; }
  function termHTML(s, tool, finished) {
    var cmd = tool === "d" ? "dotnet format whitespace " : "csfmt whitespace ";
    var h = line(prompt(s) + (cmd + s.sln + " --no-restore --verify-no-changes").split(" ").map(function (w) {
      return '<span class="tk">' + esc(w) + "</span>";
    }).join(" "));
    if (!finished) return h + line('<span class="cur"></span>');
    (tool === "d" ? s.dout : s.cout).forEach(function (l) { h += line(esc(l), "out"); });
    return h + line(prompt(s) + '<span class="cur"></span>');
  }
  function axisFor(s) {
    var max = s.d / 1000, step = max > 20 ? 5 : max > 8 ? 2 : max > 3 ? 1 : 0.5;
    var top = Math.ceil(max / step) * step;
    return { top: top * 1000, step: step };
  }
  function drawTicks(s) {
    var a = axisFor(s), h = "";
    for (var v = 0; v <= a.top / 1000 + 1e-9; v += a.step) {
      h += '<i style="--p:' + (v * 1000 / a.top) + '"><span>' + (v === 0 ? "0" : (+v.toFixed(1)) + " s") + "</span></i>";
    }
    ticks.innerHTML = h;
    cur.top = a.top;
  }
  function load(s) {
    cancelAnimationFrame(raf);
    cur = s;
    sdk.textContent = "SDK " + s.sdk;
    drawTicks(s);
    race.querySelector("[data-panes]").setAttribute("aria-label", "Race on " + s.n);
  }
  function setResult(s, show) {
    result.innerHTML = '<span class="r-c">csfmt ' + esc(s.ct) + '</span> <span class="sep">·</span> <span class="r-d">dotnet format ' +
      esc(s.dt) + '</span> <span class="sep">·</span> <span class="r-x">' + esc(s.x) + "× faster</span>";
    result.classList.toggle("pending", !show);
  }
  function bottom() { termD.scrollTop = termD.scrollHeight; termC.scrollTop = termC.scrollHeight; }
  function final(s) {
    cancelAnimationFrame(raf);
    termD.innerHTML = termHTML(s, "d", true); termC.innerHTML = termHTML(s, "c", true);
    clockD.textContent = s.dt; clockC.textContent = s.ct;
    barD.style.setProperty("--w", s.d / s.top); barC.style.setProperty("--w", s.c / s.top);
    termD.classList.remove("running"); termC.classList.remove("running");
    setResult(s, true);
    skipBtn.classList.add("off"); skipBtn.disabled = true;
    bottom();
  }
  function run() {
    var s = cur;
    started = true;
    termD.innerHTML = termHTML(s, "d", false); termC.innerHTML = termHTML(s, "c", false);
    termD.classList.add("running"); termC.classList.add("running");
    clockD.textContent = "0 ms"; clockC.textContent = "0 ms";
    barD.style.setProperty("--w", 0); barC.style.setProperty("--w", 0);
    setResult(s, false);
    skipBtn.classList.remove("off"); skipBtn.disabled = false;
    var cDone = false;
    t0 = performance.now();
    function frame(now) {
      var t = now - t0;
      if (!cDone) {
        if (t >= s.c) {
          cDone = true;
          termC.innerHTML = termHTML(s, "c", true); termC.classList.remove("running");
          clockC.textContent = s.ct; barC.style.setProperty("--w", s.c / s.top); bottom();
        } else { clockC.textContent = fmt(t); barC.style.setProperty("--w", t / s.top); }
      }
      if (t >= s.d) { final(s); return; }
      clockD.textContent = fmt(t); barD.style.setProperty("--w", t / s.top);
      raf = requestAnimationFrame(frame);
    }
    raf = requestAnimationFrame(frame);
  }

  load(data.filter(function (s) { return s.n === DEFAULT; })[0]);
  final(cur); /* the no-motion state; also what the static HTML shows */
  skipBtn.addEventListener("click", function () { final(cur); replayBtn.focus(); });
  replayBtn.addEventListener("click", function () { run(); });

  if (!reduce.matches) {
    var go = function () { if (!started) run(); };
    if ("IntersectionObserver" in window) {
      var io = new IntersectionObserver(function (es) {
        if (es.some(function (e) { return e.isIntersecting; })) { io.disconnect(); setTimeout(go, 350); }
      }, { threshold: 0.35 });
      io.observe(race);
    } else { go(); }
  }

  /* ---------- charts ---------- */
  $$("[data-chart]").forEach(function (chart) {
    var tbody = $("tbody", chart);
    $$("[data-scale]", chart).forEach(function (b) {
      b.addEventListener("click", function () {
        $$("[data-scale]", chart).forEach(function (o) { o.setAttribute("aria-pressed", o === b ? "true" : "false"); });
        chart.classList.toggle("log", b.dataset.scale === "log");
      });
    });
    $$("[data-sort-key]", chart).forEach(function (b) {
      b.addEventListener("click", function () {
        var k = b.dataset.sortKey;
        $$("[data-sort-key]", chart).forEach(function (o) { o.setAttribute("aria-pressed", o === b ? "true" : "false"); });
        var rows = $$("tr", tbody);
        rows.sort(function (a, z) {
          if (k === "name") return a.dataset.name.localeCompare(z.dataset.name);
          return parseFloat(z.dataset[k]) - parseFloat(a.dataset[k]);
        });
        rows.forEach(function (r) { tbody.appendChild(r); });
      });
    });
    var more = $("[data-more]", chart);
    if (more) {
      var label = more.textContent;
      more.addEventListener("click", function () {
        var open = chart.hasAttribute("data-collapsed");
        if (open) chart.removeAttribute("data-collapsed"); else chart.setAttribute("data-collapsed", "");
        more.setAttribute("aria-expanded", open ? "true" : "false");
        more.textContent = open ? "Show fewer" : label;
      });
    }
  });

  /* ---------- the page's own weight, measured, never hard-coded ---------- */
  window.addEventListener("load", function () {
    setTimeout(function () {
      var out = $("[data-weight]");
      if (!out || !performance.getEntriesByType) return;
      var nav = performance.getEntriesByType("navigation")[0];
      if (!nav) return;
      var res = performance.getEntriesByType("resource");
      var wire = nav.transferSize || 0, ext = 0;
      res.forEach(function (r) {
        wire += r.transferSize || 0;
        if (r.name.indexOf(location.origin) !== 0 && location.protocol !== "file:") ext++;
      });
      var kb = function (b) { return Math.round(b / 1024) + " KB"; };
      var parts = [];
      /* A cached or revalidated response reports only its headers (or nothing) as transferSize. */
      /* Only a visit that fetched every file from the network can state its own weight truthfully. */
      var fresh = [nav].concat(res).every(function (r) { return r.transferSize > 0 && r.transferSize >= (r.encodedBodySize || 0); });
      if (fresh) parts.push("This visit took <b>" + kb(wire) + "</b> over the wire");
      if (!parts.length) return;
      if (nav.domContentLoadedEventEnd > 0) parts.push("was ready in <b>" + Math.round(nav.domContentLoadedEventEnd) + " ms</b>");
      parts.push(ext === 0 ? "and made no third-party requests." : "and made " + ext + " third-party requests.");
      out.innerHTML = parts.join(", ").replace(", and", " and");
      out.hidden = false;
    }, 0);
  });
})();
