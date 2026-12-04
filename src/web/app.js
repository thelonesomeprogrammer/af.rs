// afrs review UI: swaps list pages in place through /api/items, /api/entries and
// /api/history, and filters them as you type in the search bar.
// Everything works without this script; it only saves full page loads when paging or searching.
// Data is always inserted with textContent, never parsed as HTML.
(function () {
  "use strict";
  var PER_PAGE = 10;

  function el(tag, attrs, children) {
    var n = document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach(function (k) {
        if (attrs[k] !== null && attrs[k] !== undefined) n.setAttribute(k, attrs[k]);
      });
    }
    (children || []).forEach(function (c) {
      if (c === null || c === undefined) return;
      n.appendChild(typeof c === "string" ? document.createTextNode(c) : c);
    });
    return n;
  }

  function postButton(action, page, label, cls, title, hidden, q) {
    var fields = [el("input", { type: "hidden", name: hidden || "page", value: String(page) })];
    if (q) fields.push(el("input", { type: "hidden", name: "q", value: q }));
    fields.push(el("button", { type: "submit", class: cls, title: title }, [label]));
    return el("form", { method: "post", action: action, class: "inline" }, fields);
  }

  function card(c, page, q) {
    var vars = c.vars.length
      ? c.vars.map(function (kv) {
          return el("span", { class: "var" }, [el("b", null, [kv[0]]), kv[1]]);
        })
      : [el("span", { class: "muted" }, ["nothing"])];
    var proposed = c.proposed
      ? el("code", { title: c.proposed }, [c.proposed])
      : el("span", { class: "muted" }, ["no guess"]);
    var n = c.files.length;
    var base = "/item/" + c.id;
    return el("article", { class: "card" }, [
      el("div", { class: "card-head" }, [
        el("a", { class: "card-title", href: base, title: c.src }, [c.src]),
        el("span", { class: "ago" }, [c.ago]),
      ]),
      el("div", { class: "badges" }, [
        el("span", { class: "badge kind" }, [c.kind]),
        el("span", { class: "badge tone-" + c.tone }, [c.reason]),
      ]),
      el("dl", { class: "meta" }, [
        el("dt", null, ["Would go to"]),
        el("dd", null, [proposed]),
        el("dt", null, ["Identified"]),
        el("dd", { class: "vars-inline" }, vars),
      ]),
      el("details", { class: "files" }, [
        el("summary", null, [n + " source file" + (n === 1 ? "" : "s")]),
        el("ul", null, c.files.map(function (f) {
          return el("li", null, [el("code", null, [f])]);
        })),
      ]),
      el("div", { class: "actions" }, [
        el("a", { class: "btn primary", href: base }, ["Fix"]),
        postButton(base + "/retry", page, "Retry", "", "Run automatic identification again", null, q),
        c.manual
          ? postButton(base + "/dismiss", page, "Cancel", "danger", "Take it off this list", null, q)
          : postButton(base + "/dismiss", page, "Dismiss", "danger", "Leave these files alone", null, q),
      ]),
    ]);
  }

  function row(e) {
    var name = e.href ? el("a", { href: e.href }, [e.name + "/"]) : document.createTextNode(e.name);
    var status = null;
    if (!e.dir) {
      status = e.status
        ? el("span", { class: "chip", title: e.status }, [e.status])
        : el("span", { class: "chip new" }, ["new"]);
    }
    return el("li", { class: "row " + (e.dir ? "dir" : "file") }, [
      el("span", { class: "name" }, [name]),
      status,
      e.placed
        ? postButton("/add", e.path, "Re-import", "small",
            "Import it again with new details; the earlier placement is undone when you apply", "path")
        : postButton("/add", e.path, e.dir ? "Import folder" : "Import", "small", null, "path"),
    ]);
  }

  function historyCard(b, page, q) {
    return el("article", { class: "card" }, [
      el("div", { class: "card-head" }, [
        el("span", { class: "card-title", title: b.title }, [b.title]),
        el("span", { class: "ago" }, [b.ago]),
      ]),
      el("div", { class: "badges" }, [el("span", { class: "badge kind" }, [b.action])]),
      el("ul", { class: "moves" }, b.moves.map(function (m) {
        return el("li", null, [
          el("code", { class: "src", title: m[0] }, [m[0]]),
          el("span", { class: "arrow" }, ["↓"]),
          el("code", { class: "dst", title: m[1] }, [m[1]]),
        ]);
      })),
      el("div", { class: "actions" }, [
        postButton("/history/" + b.batch + "/undo", page, "Undo", "danger", "Revert this batch", null, q),
      ]),
    ]);
  }

  function noMatches(q) {
    return el("p", { class: "panel muted no-matches" }, [
      q ? "No matches for “" + q + "”." : "Nothing matches this filter.",
    ]);
  }

  function pageNumbers(page, pages) {
    var out = [];
    for (var n = 1; n <= pages; n++) {
      if (n === 1 || n === pages || Math.abs(n - page) <= 1) out.push(n);
      else if (out[out.length - 1] !== null) out.push(null);
    }
    return out;
  }

  function pager(page, pages, total, href) {
    if (pages <= 1) return null;
    function link(n, label, cls) {
      return el("a", { href: href(n), "data-page": String(n), class: cls }, [label]);
    }
    var nums = pageNumbers(page, pages).map(function (n) {
      if (n === null) return el("span", { class: "gap" }, ["…"]);
      if (n === page) return el("span", { class: "num current", "aria-current": "page" }, [String(n)]);
      return link(n, String(n), "num");
    });
    var first = (page - 1) * PER_PAGE + 1;
    var last = Math.min(first + PER_PAGE - 1, total);
    return el("nav", { class: "pager", "aria-label": "Pages" }, [
      page > 1 ? link(page - 1, "‹ Prev", "step") : el("span", { class: "step disabled" }, ["‹ Prev"]),
      el("span", { class: "nums" }, nums),
      page < pages ? link(page + 1, "Next ›", "step") : el("span", { class: "step disabled" }, ["Next ›"]),
      el("span", { class: "range" }, [first + "–" + last + " of " + total]),
    ]);
  }

  // The filter of a list, as a query-string suffix ("&q=...&unplaced=1").
  function filterQuery(list) {
    var q = list.getAttribute("data-q") || "";
    var out = q ? "&q=" + encodeURIComponent(q) : "";
    if (list.getAttribute("data-unplaced")) out += "&unplaced=1";
    return out;
  }

  function render(list, data) {
    var api = list.getAttribute("data-api");
    var dir = list.getAttribute("data-dir");
    var q = data.q || "";
    var extra = filterQuery(list);
    var body, href;
    if (api === "/api/items") {
      body = el("div", { class: "cards" }, data.items.map(function (c) { return card(c, data.page, q); }));
      href = function (n) { return "/?page=" + n + extra; };
      var count = document.getElementById("count");
      if (count) {
        var one = data.total === 1;
        count.textContent = q
          ? data.total + " matching item" + (one ? "" : "s")
          : data.total + " item" + (one ? "" : "s") + " need" + (one ? "s" : "") + " attention";
      }
    } else if (api === "/api/history") {
      body = el("div", { class: "cards" }, data.batches.map(function (b) { return historyCard(b, data.page, q); }));
      href = function (n) { return "/history?page=" + n + extra; };
    } else {
      body = el("ul", { class: "rows" }, data.entries.map(row));
      href = function (n) { return "/add?dir=" + encodeURIComponent(dir) + "&page=" + n + extra; };
    }
    while (list.firstChild) list.removeChild(list.firstChild);
    if (data.total === 0) list.appendChild(noMatches(q));
    list.appendChild(body);
    var p = pager(data.page, data.pages, data.total, href);
    if (p) list.appendChild(p);
    return href(data.page);
  }

  // mode: "push" (paging), "replace" (searching) or null (back/forward).
  function load(list, page, mode) {
    var url = list.getAttribute("data-api") + "?page=" + page + filterQuery(list);
    var dir = list.getAttribute("data-dir");
    if (dir) url += "&dir=" + encodeURIComponent(dir);
    var seq = (list._seq = (list._seq || 0) + 1);
    list.classList.add("loading");
    return fetch(url, { credentials: "same-origin", headers: { Accept: "application/json" } })
      .then(function (r) {
        if (!r.ok) throw new Error("HTTP " + r.status);
        return r.json();
      })
      .then(function (data) {
        if (seq !== list._seq) return; // a newer search is on its way
        var href = render(list, data);
        if (mode === "push") history.pushState({ page: data.page }, "", href);
        if (mode === "replace") history.replaceState({ page: data.page }, "", href);
        list.classList.remove("loading");
        var top = list.getBoundingClientRect().top;
        if (top < 0) list.scrollIntoView({ block: "start" });
      });
  }

  // Copy the search form's values onto the list. Returns whether they changed.
  function takeFilter(list, form) {
    var q = form.elements.q ? form.elements.q.value.trim() : "";
    var box = form.elements.unplaced;
    var unplaced = box && box.checked ? "1" : "";
    var changed = q !== (list.getAttribute("data-q") || "") ||
      unplaced !== (list.getAttribute("data-unplaced") || "");
    list.setAttribute("data-q", q);
    if (unplaced) list.setAttribute("data-unplaced", "1");
    else list.removeAttribute("data-unplaced");
    return changed;
  }

  document.addEventListener("DOMContentLoaded", function () {
    var list = document.getElementById("list");
    if (!list || !window.fetch) return;
    list.addEventListener("click", function (ev) {
      var a = ev.target.closest("a[data-page]");
      if (!a || ev.ctrlKey || ev.metaKey || ev.shiftKey || ev.button !== 0) return;
      ev.preventDefault();
      load(list, a.getAttribute("data-page"), "push").catch(function () {
        window.location.href = a.href;
      });
    });
    var form = document.getElementById("search");
    if (form) {
      var timer = null;
      var search = function () {
        clearTimeout(timer);
        if (!takeFilter(list, form)) return;
        load(list, 1, "replace").catch(function () { form.submit(); });
      };
      form.addEventListener("input", function (ev) {
        clearTimeout(timer);
        timer = setTimeout(search, ev.target.type === "checkbox" ? 0 : 250);
      });
      form.addEventListener("submit", function (ev) {
        ev.preventDefault();
        takeFilter(list, form);
        load(list, 1, "replace").catch(function () { form.submit(); });
      });
    }
    window.addEventListener("popstate", function () {
      var params = new URLSearchParams(window.location.search);
      var page = params.get("page") || "1";
      if (form) {
        if (form.elements.q) form.elements.q.value = params.get("q") || "";
        if (form.elements.unplaced) form.elements.unplaced.checked = !!params.get("unplaced");
        takeFilter(list, form);
      }
      load(list, page, null).catch(function () { window.location.reload(); });
    });
  });
})();
