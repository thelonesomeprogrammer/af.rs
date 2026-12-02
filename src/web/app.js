// afrs review UI: swaps list pages in place through /api/items and /api/entries.
// Everything works without this script; it only saves full page loads when paging.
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

  function postButton(action, page, label, cls, title, hidden) {
    var fields = [el("input", { type: "hidden", name: hidden || "page", value: String(page) })];
    fields.push(el("button", { type: "submit", class: cls, title: title }, [label]));
    return el("form", { method: "post", action: action, class: "inline" }, fields);
  }

  function card(c, page) {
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
        postButton(base + "/retry", page, "Retry", "", "Run automatic identification again"),
        c.manual
          ? postButton(base + "/dismiss", page, "Cancel", "danger", "Take it off this list")
          : postButton(base + "/dismiss", page, "Dismiss", "danger", "Leave these files alone"),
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
      postButton("/add", e.path, e.dir ? "Import folder" : "Import", "small", null, "path"),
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

  function render(list, data) {
    var api = list.getAttribute("data-api");
    var dir = list.getAttribute("data-dir");
    var body, href;
    if (api === "/api/items") {
      body = el("div", { class: "cards" }, data.items.map(function (c) { return card(c, data.page); }));
      href = function (n) { return "/?page=" + n; };
      var count = document.getElementById("count");
      if (count) {
        var one = data.total === 1;
        count.textContent = data.total + " item" + (one ? "" : "s") + " need" + (one ? "s" : "") + " attention";
      }
    } else {
      body = el("ul", { class: "rows" }, data.entries.map(row));
      href = function (n) { return "/add?dir=" + encodeURIComponent(dir) + "&page=" + n; };
    }
    while (list.firstChild) list.removeChild(list.firstChild);
    list.appendChild(body);
    var p = pager(data.page, data.pages, data.total, href);
    if (p) list.appendChild(p);
    return href(data.page);
  }

  function load(list, page, push) {
    var url = list.getAttribute("data-api") + "?page=" + page;
    var dir = list.getAttribute("data-dir");
    if (dir) url += "&dir=" + encodeURIComponent(dir);
    list.classList.add("loading");
    return fetch(url, { credentials: "same-origin", headers: { Accept: "application/json" } })
      .then(function (r) {
        if (!r.ok) throw new Error("HTTP " + r.status);
        return r.json();
      })
      .then(function (data) {
        var href = render(list, data);
        if (push) history.pushState({ page: data.page }, "", href);
        list.classList.remove("loading");
        var top = list.getBoundingClientRect().top;
        if (top < 0) list.scrollIntoView({ block: "start" });
      });
  }

  document.addEventListener("DOMContentLoaded", function () {
    var list = document.getElementById("list");
    if (!list || !window.fetch) return;
    list.addEventListener("click", function (ev) {
      var a = ev.target.closest("a[data-page]");
      if (!a || ev.ctrlKey || ev.metaKey || ev.shiftKey || ev.button !== 0) return;
      ev.preventDefault();
      load(list, a.getAttribute("data-page"), true).catch(function () {
        window.location.href = a.href;
      });
    });
    window.addEventListener("popstate", function () {
      var page = new URLSearchParams(window.location.search).get("page") || "1";
      load(list, page, false).catch(function () { window.location.reload(); });
    });
  });
})();
